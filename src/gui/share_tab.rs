use std::mem;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui::{self, Color32, RichText};
use egui_file_dialog::FileDialog;

use super::chat_panel::{ChatPanel, HostControls};
use super::circuit_window::CircuitWindow;
use crate::chat_protocol::CHAT_PATH;
use crate::keystore::KeyStore;
use crate::password_guard::MIN_PASSWORD_CHARS;
use crate::remote::RemoteClient;
use crate::share::{Share, ShareOptions};

const HOST_NICK: &str = "host";

enum StartEvent {
    Progress(String),
    Done(Result<Box<Share>, String>),
}

enum ShareState {
    Idle {
        error: Option<String>,
    },
    Starting {
        progress: String,
        events: Receiver<StartEvent>,
    },
    Running(Box<Share>),
}

/// Tab that shares a local directory as an onion service.
pub struct ShareTab {
    context: egui::Context,
    keys: KeyStore,
    directory: String,
    client_auth: bool,
    allow_upload: bool,
    chat: bool,
    use_password: bool,
    password: String,
    host_chat: Option<ChatPanel>,
    circuits: Option<CircuitWindow>,
    dialog: FileDialog,
    state: ShareState,
}

impl ShareTab {
    pub fn new(context: egui::Context, keys: KeyStore) -> Self {
        ShareTab {
            context,
            keys,
            directory: String::new(),
            client_auth: false,
            allow_upload: false,
            chat: false,
            use_password: false,
            password: String::new(),
            host_chat: None,
            circuits: None,
            dialog: FileDialog::new(),
            state: ShareState::Idle { error: None },
        }
    }

    /// Applies what the background start has reported since the last frame.
    pub fn poll(&mut self) {
        let ShareState::Starting { progress, events } = &mut self.state else {
            return;
        };
        while let Ok(event) = events.try_recv() {
            match event {
                StartEvent::Progress(line) => *progress = line,
                StartEvent::Done(Ok(share)) => {
                    // The host talks to its own server directly, without Tor
                    self.host_chat = share
                        .local_url
                        .join(CHAT_PATH)
                        .ok()
                        .filter(|_| share.chat)
                        .and_then(|url| {
                            let mut client = RemoteClient::new(None).ok()?;
                            if share.password_protected {
                                client.set_password(self.password.clone());
                            }
                            Some(ChatPanel::join(
                                self.context.clone(),
                                client,
                                url,
                                HOST_NICK,
                                self.keys.clone(),
                                share
                                    .chat_room
                                    .clone()
                                    .zip(share.keyshare.clone())
                                    .map(|(room, keyshare)| HostControls { room, keyshare }),
                            ))
                        });
                    self.circuits = Some(CircuitWindow::new(share.tor_control.clone()));
                    self.state = ShareState::Running(share);
                    return;
                }
                StartEvent::Done(Err(error)) => {
                    self.state = ShareState::Idle { error: Some(error) };
                    return;
                }
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.dialog.update(ui.ctx());
        if let Some(path) = self.dialog.take_picked() {
            self.directory = path.display().to_string();
        }
        match &self.state {
            ShareState::Idle { error } => {
                let error = error.clone();
                self.show_form(ui, error.as_deref());
            }
            ShareState::Starting { progress, .. } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(progress.as_str());
                });
                ui.label("Tor is connecting, the first time this takes up to a minute.");
            }
            ShareState::Running(_) => self.show_running(ui),
        }
    }

    fn show_form(&mut self, ui: &mut egui::Ui, error: Option<&str>) {
        ui.heading("Share a directory over Tor");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Directory:");
            ui.add(
                egui::TextEdit::singleline(&mut self.directory)
                    .hint_text("/path/to/folder")
                    .desired_width(420.0),
            );
            if ui.button("Choose …").clicked() {
                self.dialog.pick_directory();
            }
        });
        ui.checkbox(&mut self.allow_upload, "Allow uploads into this directory");
        ui.checkbox(
            &mut self.chat,
            "Offer a chat for everyone connected (nothing is stored)",
        );
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.use_password, "Require a password:");
            ui.add_enabled(
                self.use_password,
                egui::TextEdit::singleline(&mut self.password)
                    .password(true)
                    .hint_text(format!("at least {MIN_PASSWORD_CHARS} characters"))
                    .desired_width(220.0),
            );
        });
        ui.checkbox(
            &mut self.client_auth,
            "Also require a client auth key (strictest, visitors need the key)",
        );
        ui.add_space(8.0);
        let password_ok = !self.use_password || self.password.chars().count() >= MIN_PASSWORD_CHARS;
        let ready = !self.directory.trim().is_empty() && password_ok;
        if ui
            .add_enabled(ready, egui::Button::new("Start sharing"))
            .clicked()
        {
            self.start();
        }
        if let Some(error) = error {
            ui.add_space(8.0);
            ui.colored_label(Color32::RED, error);
        }
    }

    fn start(&mut self) {
        let directory = PathBuf::from(self.directory.trim());
        let options = ShareOptions {
            client_auth: self.client_auth,
            allow_upload: self.allow_upload,
            chat: self.chat,
            password: self.use_password.then(|| self.password.clone()),
            chat_observer: None,
            keys: self.keys.clone(),
        };
        let context = self.context.clone();
        let (sender, events) = mpsc::channel();
        self.state = ShareState::Starting {
            progress: "Starting ...".to_owned(),
            events,
        };
        thread::spawn(move || {
            // Sends fail only when the window is closed, then nobody waits for the result
            let mut progress = |line: &str| {
                let _ = sender.send(StartEvent::Progress(line.to_owned()));
                context.request_repaint();
            };
            let result = Share::start(&directory, options, &mut progress);
            let _ = sender.send(StartEvent::Done(
                result.map(Box::new).map_err(|error| format!("{error:#}")),
            ));
            context.request_repaint();
        });
    }

    fn show_running(&mut self, ui: &mut egui::Ui) {
        if let Some(chat) = &mut self.host_chat {
            chat.poll();
            egui::Panel::right("host_chat")
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| chat.show(ui));
        }
        let ShareState::Running(share) = &self.state else {
            return;
        };
        ui.heading("Sharing");
        ui.label(format!("Directory: {}", share.root.display()));
        ui.add_space(8.0);
        copyable(ui, "Address", &share.address);
        if let Some(key) = &share.private_key {
            copyable(ui, "Private key", key);
        }
        if !share.password_protected && share.private_key.is_none() {
            ui.colored_label(
                Color32::YELLOW,
                "Public: anyone who knows the address can download everything.",
            );
        }
        copyable(ui, "Command for the other side", &share.browse_command());
        if share.password_protected {
            ui.label("Visitors need the password. Tell it to them separately.");
        }
        if share.allow_upload {
            ui.label("Uploads are allowed and land in the shared directory.");
        }
        ui.add_space(8.0);
        ui.label("It can take a minute or two until the address is reachable.");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if let Some(circuits) = &mut self.circuits {
                circuits.button(ui);
            }
            if ui.button("Stop sharing").clicked() {
                self.stop();
            }
        });
        if let Some(circuits) = &mut self.circuits {
            circuits.show(ui.ctx());
        }
    }

    fn stop(&mut self) {
        self.host_chat = None;
        self.circuits = None;
        let state = mem::replace(&mut self.state, ShareState::Idle { error: None });
        let ShareState::Running(share) = state else {
            return;
        };
        // Stopping waits for running downloads, which must not freeze the window
        thread::spawn(move || {
            if let Err(error) = share.stop() {
                eprintln!("Share ended with an error: {error:#}");
            }
        });
    }
}

fn copyable(ui: &mut egui::Ui, label: &str, value: &str) {
    // The button sits beside the label: beside a long address it would be pushed
    // past the edge of this column and into the chat
    ui.horizontal(|ui| {
        ui.label(label);
        if ui.small_button("Copy").clicked() {
            ui.ctx().copy_text(value.to_owned());
        }
    });
    ui.add(egui::Label::new(RichText::new(value).monospace()).wrap());
    ui.add_space(4.0);
}
