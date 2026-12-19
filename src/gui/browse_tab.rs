use std::env;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui::{self, Color32, RichText};
use egui_file_dialog::FileDialog;
use reqwest::Url;

use super::chat_panel::ChatPanel;
use super::circuit_window::CircuitWindow;
use crate::chat_protocol::{CHAT_PATH, DEFAULT_NICK};
use crate::connection::{Connection, ConnectionRequest};
use crate::keystore::KeyStore;
use crate::listing::Entry;
use crate::listing::Listing;
use crate::remote::FetchError;
use crate::transfer::{self, TransferEvent};

const FIELD_WIDTH: f32 = 480.0;

enum BrowseEvent {
    Progress(String),
    Connected(Result<Connection, String>),
    Listed {
        url: Url,
        result: Result<Listing, FetchError>,
    },
    Transfer(TransferEvent),
}

/// What a click in the listing asks for; applied after drawing to keep borrows simple.
enum Action {
    Open(Url),
    Download(Entry),
    Up,
    Reload,
    Disconnect,
    SubmitPassword,
    ChooseUpload,
}

/// Tab that browses and downloads from a remote directory.
pub struct BrowseTab {
    context: egui::Context,
    keys: KeyStore,
    address: String,
    key: String,
    force_tor: bool,
    download_dir: String,
    dialog: FileDialog,
    upload_dialog: FileDialog,
    sender: Sender<BrowseEvent>,
    events: Receiver<BrowseEvent>,
    connecting: bool,
    connection: Option<Connection>,
    circuits: Option<CircuitWindow>,
    current: Option<Url>,
    loading: bool,
    entries: Vec<Entry>,
    upload_allowed: bool,
    chat_available: bool,
    chat: Option<ChatPanel>,
    nick: String,
    needs_password: bool,
    password: String,
    status: String,
    error: Option<String>,
}

impl BrowseTab {
    pub fn new(context: egui::Context, keys: KeyStore) -> Self {
        let (sender, events) = mpsc::channel();
        BrowseTab {
            context,
            keys,
            address: String::new(),
            key: String::new(),
            force_tor: false,
            download_dir: default_download_dir().display().to_string(),
            dialog: FileDialog::new(),
            upload_dialog: FileDialog::new(),
            sender,
            events,
            connecting: false,
            connection: None,
            circuits: None,
            current: None,
            loading: false,
            entries: Vec::new(),
            upload_allowed: false,
            chat_available: false,
            chat: None,
            nick: DEFAULT_NICK.to_owned(),
            needs_password: false,
            password: String::new(),
            status: String::new(),
            error: None,
        }
    }

    /// Applies what background work has reported since the last frame.
    pub fn poll(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                BrowseEvent::Progress(line) => self.status = line,
                BrowseEvent::Connected(Ok(connection)) => {
                    self.connecting = false;
                    let root = connection.root.clone();
                    self.circuits = connection.tor_control.clone().map(CircuitWindow::new);
                    self.connection = Some(connection);
                    self.load(root);
                }
                BrowseEvent::Connected(Err(error)) => {
                    self.connecting = false;
                    self.status.clear();
                    self.error = Some(error);
                }
                BrowseEvent::Listed { url, result } => self.apply_listing(url, result),
                BrowseEvent::Transfer(event) => {
                    let uploaded = matches!(event, TransferEvent::Uploaded { result: Ok(()), .. });
                    self.status = event.describe();
                    if let (true, Some(current)) = (uploaded, self.current.clone()) {
                        self.load(current);
                    }
                }
            }
        }
    }

    fn apply_listing(&mut self, url: Url, result: Result<Listing, FetchError>) {
        // A slow answer for a directory the user has already left is stale
        if self.current.as_ref() != Some(&url) {
            return;
        }
        self.loading = false;
        match result {
            Ok(listing) => {
                self.status = format!("{} entries", listing.entries.len());
                self.error = None;
                self.entries = listing.entries;
                self.upload_allowed = listing.upload;
                self.chat_available = listing.chat;
            }
            Err(FetchError::Unauthorized) => {
                self.needs_password = true;
                self.status = "The server requires a password".to_owned();
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.dialog.update(ui.ctx());
        if let Some(path) = self.dialog.take_picked() {
            self.download_dir = path.display().to_string();
        }
        if let Some(circuits) = &mut self.circuits {
            circuits.show(ui.ctx());
        }
        self.upload_dialog.update(ui.ctx());
        if let Some(path) = self.upload_dialog.take_picked() {
            self.upload(path);
        }
        if self.connection.is_some() {
            self.show_listing(ui);
        } else {
            self.show_form(ui);
        }
    }

    fn show_form(&mut self, ui: &mut egui::Ui) {
        ui.heading("Open a directory behind an address");
        ui.add_space(8.0);
        egui::Grid::new("browse_form")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("Address:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.address)
                        .hint_text("http://….onion/ or https://example.org/files/")
                        .desired_width(FIELD_WIDTH),
                );
                ui.end_row();
                ui.label("Key:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.key)
                        .hint_text("private client auth key, if protected")
                        .password(true)
                        .desired_width(FIELD_WIDTH),
                );
                ui.end_row();
                ui.label("Save downloads to:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.download_dir)
                            .desired_width(FIELD_WIDTH - 100.0),
                    );
                    if ui.button("Choose …").clicked() {
                        self.dialog.pick_directory();
                    }
                });
                ui.end_row();
            });
        ui.checkbox(&mut self.force_tor, "Fetch regular domains over Tor too");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let ready = !self.connecting && !self.address.trim().is_empty();
            if ui
                .add_enabled(ready, egui::Button::new("Connect"))
                .clicked()
            {
                self.connect();
            }
            if self.connecting {
                ui.spinner();
                ui.label(self.status.as_str());
            }
        });
        self.show_error(ui);
    }

    fn connect(&mut self) {
        self.connecting = true;
        self.error = None;
        self.status = "Connecting ...".to_owned();
        let address = self.address.trim().to_owned();
        let key = self.key.trim().to_owned();
        let force_tor = self.force_tor;
        let sender = self.sender.clone();
        let context = self.context.clone();
        let keys = self.keys.clone();
        thread::spawn(move || {
            let request = ConnectionRequest {
                address: &address,
                key: (!key.is_empty()).then_some(key.as_str()),
                socks: None,
                force_tor,
                keys: &keys,
            };
            // Sends fail only when the window is closed, then nobody waits for the result
            let mut progress = |line: &str| {
                let _ = sender.send(BrowseEvent::Progress(line.to_owned()));
                context.request_repaint();
            };
            let result = Connection::open(&request, &mut progress);
            let _ = sender.send(BrowseEvent::Connected(
                result.map_err(|error| format!("{error:#}")),
            ));
            context.request_repaint();
        });
    }

    fn load(&mut self, url: Url) {
        let Some(connection) = &self.connection else {
            return;
        };
        let client = connection.client.clone();
        self.current = Some(url.clone());
        self.loading = true;
        self.error = None;
        self.status = format!("Loading {url} ...");
        let sender = self.sender.clone();
        let context = self.context.clone();
        thread::spawn(move || {
            let result = client.list(&url);
            // Sends fail only when the window is closed
            let _ = sender.send(BrowseEvent::Listed { url, result });
            context.request_repaint();
        });
    }

    fn show_listing(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        if self.chat_available {
            self.show_chat(ui);
        }
        let at_root = match (&self.current, &self.connection) {
            (Some(current), Some(connection)) => {
                current.path().len() <= connection.root.path().len()
            }
            _ => true,
        };
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!at_root && !self.loading, egui::Button::new("⬅ Back"))
                .clicked()
            {
                action = Some(Action::Up);
            }
            if ui
                .add_enabled(!self.loading, egui::Button::new("⟳ Reload"))
                .clicked()
            {
                action = Some(Action::Reload);
            }
            if ui.button("Disconnect").clicked() {
                action = Some(Action::Disconnect);
            }
            if let Some(circuits) = &mut self.circuits {
                circuits.button(ui);
            }
            if self.upload_allowed && ui.button("⬆ Upload file …").clicked() {
                action = Some(Action::ChooseUpload);
            }
            if let Some(current) = &self.current {
                ui.label(RichText::new(current.as_str()).monospace());
            }
        });
        if self.needs_password {
            ui.horizontal(|ui| {
                ui.label("Password:");
                let field = ui.add(egui::TextEdit::singleline(&mut self.password).password(true));
                let entered =
                    field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if ui.button("Log in").clicked() || entered {
                    action = Some(Action::SubmitPassword);
                }
            });
        }
        ui.separator();

        let bottom_height = ui.spacing().interact_size.y * 2.5;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .max_height(ui.available_height() - bottom_height)
            .show(ui, |ui| {
                if self.loading {
                    ui.spinner();
                }
                for entry in &self.entries {
                    ui.horizontal(|ui| {
                        if entry.is_dir {
                            if ui.link(format!("📁 {}/", entry.name)).clicked() {
                                action = Some(Action::Open(entry.url.clone()));
                            }
                        } else {
                            if ui.button("⬇").on_hover_text("Download").clicked() {
                                action = Some(Action::Download(entry.clone()));
                            }
                            ui.label(format!("📄 {}", entry.name));
                        }
                    });
                }
            });

        ui.separator();
        ui.label(self.status.as_str());
        ui.label(RichText::new(format!("Saving downloads to: {}", self.download_dir)).weak());
        self.show_error(ui);

        if let Some(action) = action {
            self.apply(action);
        }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::Open(url) => self.load(url),
            Action::Download(entry) => self.download(entry),
            Action::Up => {
                let parent = self.current.as_ref().and_then(|url| url.join("../").ok());
                if let Some(parent) = parent {
                    self.load(parent);
                }
            }
            Action::Reload => {
                if let Some(current) = self.current.clone() {
                    self.load(current);
                }
            }
            Action::Disconnect => {
                // Dropping the connection stops its tor process
                self.chat = None;
                self.circuits = None;
                self.connection = None;
                self.current = None;
                self.entries.clear();
                self.upload_allowed = false;
                self.chat_available = false;
                self.needs_password = false;
                self.password.clear();
                self.status.clear();
                self.error = None;
            }
            Action::ChooseUpload => self.upload_dialog.pick_file(),
            Action::SubmitPassword => {
                let password = std::mem::take(&mut self.password);
                if let Some(connection) = &mut self.connection {
                    connection.client.set_password(password);
                }
                self.needs_password = false;
                if let Some(current) = self.current.clone() {
                    self.load(current);
                }
            }
        }
    }

    fn download(&mut self, entry: Entry) {
        let directory = PathBuf::from(self.download_dir.trim());
        if !directory.is_dir() {
            self.error = Some(format!(
                "Download folder {} does not exist",
                directory.display()
            ));
            return;
        }
        let Some(connection) = &self.connection else {
            return;
        };
        self.status = format!("Starting download of {} ...", entry.name);
        let sender = self.sender.clone();
        let context = self.context.clone();
        transfer::spawn_download(connection.client.clone(), entry, directory, move |event| {
            // Sends fail only when the window is closed
            let _ = sender.send(BrowseEvent::Transfer(event));
            context.request_repaint();
        });
    }

    fn upload(&mut self, path: PathBuf) {
        let (Some(connection), Some(current)) = (&self.connection, &self.current) else {
            return;
        };
        self.status = format!("Uploading {} ...", path.display());
        let sender = self.sender.clone();
        let context = self.context.clone();
        let client = connection.client.clone();
        transfer::spawn_upload(client, path, current.clone(), move |event| {
            // Sends fail only when the window is closed
            let _ = sender.send(BrowseEvent::Transfer(event));
            context.request_repaint();
        });
    }

    /// The chat is joined only on request, so browsing alone does not show up in it.
    fn show_chat(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("browse_chat")
            .resizable(true)
            .default_size(300.0)
            .show(ui, |ui| {
                if let Some(chat) = &mut self.chat {
                    chat.poll();
                    chat.show(ui);
                    return;
                }
                ui.heading("Chat");
                ui.label("This share offers a chat. Nothing is stored.");
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(egui::TextEdit::singleline(&mut self.nick).desired_width(140.0));
                });
                if ui.button("Join the chat").clicked() {
                    self.join_chat();
                }
            });
    }

    fn join_chat(&mut self) {
        let Some(connection) = &self.connection else {
            return;
        };
        let Ok(url) = connection.root.join(CHAT_PATH) else {
            return;
        };
        let client = connection.client.clone();
        self.chat = Some(ChatPanel::join(
            self.context.clone(),
            client,
            url,
            &self.nick,
            self.keys.clone(),
            None,
        ));
    }

    fn show_error(&self, ui: &mut egui::Ui) {
        if let Some(error) = &self.error {
            ui.add_space(6.0);
            ui.colored_label(Color32::RED, error.as_str());
        }
    }
}

fn default_download_dir() -> PathBuf {
    let downloads = env::var_os("HOME").map(|home| PathBuf::from(home).join("Downloads"));
    match downloads {
        Some(directory) if directory.is_dir() => directory,
        _ => env::current_dir().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::server;

    const WAIT: Duration = Duration::from_secs(10);
    const FRAME_PAUSE: Duration = Duration::from_millis(20);

    fn wait_until(tab: &mut BrowseTab, done: impl Fn(&BrowseTab) -> bool) {
        let context = tab.context.clone();
        let deadline = Instant::now() + WAIT;
        while !done(tab) {
            assert!(
                Instant::now() < deadline,
                "timed out, status: {}",
                tab.status
            );
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                tab.poll();
                tab.show(ui);
            });
            // Without a renderer nobody uploads the textures, so they are discarded
            output.textures_delta.clear();
            thread::sleep(FRAME_PAUSE);
        }
    }

    fn names(tab: &BrowseTab) -> Vec<&str> {
        tab.entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect()
    }

    #[test]
    fn browses_and_downloads_from_a_local_share() {
        let shared = tempfile::tempdir().unwrap();
        fs::write(shared.path().join("a.txt"), "inhalt").unwrap();
        fs::create_dir(shared.path().join("sub")).unwrap();
        fs::write(shared.path().join("sub").join("b.txt"), "b").unwrap();
        let out = tempfile::tempdir().unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let state = server::ServerState {
            root: Arc::new(shared.path().canonicalize().unwrap()),
            upload: true,
            chat: None,
            password: None,
            keyshare: None,
        };
        runtime.spawn(server::serve(listener, state, std::future::pending()));

        let mut tab = BrowseTab::new(
            egui::Context::default(),
            KeyStore::at(out.path().join(".keys")),
        );
        tab.address = format!("http://{address}/");
        tab.download_dir = out.path().display().to_string();
        tab.connect();
        wait_until(&mut tab, |tab| !tab.entries.is_empty());
        assert_eq!(names(&tab), ["sub", "a.txt"]);
        assert!(tab.upload_allowed && !tab.chat_available);

        let upload_source = out.path().join("hoch.txt");
        fs::write(&upload_source, "hochgeladen").unwrap();
        tab.upload(upload_source);
        wait_until(&mut tab, |tab| tab.entries.len() == 3);
        assert_eq!(
            fs::read_to_string(shared.path().join("hoch.txt")).unwrap(),
            "hochgeladen"
        );

        let file = tab.entries[1].clone();
        tab.apply(Action::Download(file));
        wait_until(&mut tab, |tab| tab.status.contains("saved"));
        assert_eq!(
            fs::read_to_string(out.path().join("a.txt")).unwrap(),
            "inhalt"
        );

        let directory = tab.entries[0].url.clone();
        tab.apply(Action::Open(directory));
        wait_until(&mut tab, |tab| !tab.loading);
        assert_eq!(names(&tab), ["b.txt"]);

        tab.apply(Action::Up);
        wait_until(&mut tab, |tab| !tab.loading);
        assert_eq!(names(&tab), ["sub", "a.txt", "hoch.txt"]);
    }
}
