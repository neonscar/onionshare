use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use eframe::egui::{self, Color32, RichText};
use reqwest::Url;

use crate::chat_client::{ChatClient, ChatEvent};
use crate::chat_protocol::{MAX_NICK_CHARS, MAX_TEXT_CHARS};
use crate::chat_room::{ChatRoom, Participant};
use crate::keyshare::KeyshareDesk;
use crate::keystore::KeyStore;
use crate::remote::RemoteClient;

const MAX_LINES: usize = 500;

/// What the host of a share sees in its own chat: who is connected, and keyshares.
pub struct HostControls {
    pub room: Arc<ChatRoom>,
    pub keyshare: Arc<KeyshareDesk>,
}

/// Chat view of one share, used by the browse tab and by the host in the share tab.
pub struct ChatPanel {
    client: ChatClient,
    events: Receiver<ChatEvent>,
    nick: String,
    input: String,
    lines: Vec<(String, String)>,
    error: Option<String>,
    keyshare_offered: bool,
    host: Option<HostControls>,
}

impl ChatPanel {
    /// Joins the chat at `url` (the share's `/.chat/`).
    pub fn join(
        context: egui::Context,
        client: RemoteClient,
        url: Url,
        nick: &str,
        keys: KeyStore,
        host: Option<HostControls>,
    ) -> Self {
        let (sender, events) = mpsc::channel();
        let client = ChatClient::start(client, url, nick, keys, move |event| {
            // Sends fail only when the panel is gone, then nobody shows the message
            let _ = sender.send(event);
            context.request_repaint();
        });
        ChatPanel {
            client,
            events,
            nick: nick.to_owned(),
            input: String::new(),
            lines: Vec::new(),
            error: None,
            keyshare_offered: false,
            host,
        }
    }

    pub fn poll(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                ChatEvent::Message(message) => {
                    self.push_line(message.nick, message.text);
                    self.error = None;
                }
                ChatEvent::Error(error) => self.error = Some(error),
                ChatEvent::KeyshareOffered => self.keyshare_offered = true,
                ChatEvent::KeyshareDone(Ok(())) => self.push_line(
                    "*".to_owned(),
                    "Keys exchanged. Your key is stored in .keys.".to_owned(),
                ),
                ChatEvent::KeyshareDone(Err(error)) => self.error = Some(error),
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading("Chat");
        ui.label(
            RichText::new("Only people connected now can read along. Nothing is stored.").weak(),
        );
        ui.horizontal(|ui| {
            ui.label("Name:");
            ui.add(
                egui::TextEdit::singleline(&mut self.nick)
                    .char_limit(MAX_NICK_CHARS)
                    .desired_width(140.0),
            );
        });
        self.show_participants(ui);
        self.show_keyshare_offer(ui);
        ui.separator();
        let input_height = ui.spacing().interact_size.y * 3.0;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .stick_to_bottom(true)
            .max_height(ui.available_height() - input_height)
            .show(ui, |ui| {
                for (nick, text) in &self.lines {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(nick).strong());
                        ui.label(text);
                    });
                }
            });
        if let Some(error) = &self.error {
            ui.colored_label(Color32::RED, error);
        }
        ui.horizontal(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .char_limit(MAX_TEXT_CHARS)
                    .hint_text("Message")
                    .desired_width(ui.available_width() - 60.0),
            );
            let entered =
                field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if (ui.button("Send").clicked() || entered) && !self.input.trim().is_empty() {
                let text = std::mem::take(&mut self.input);
                self.client.send(&self.nick, &text);
                field.request_focus();
            }
        });
    }

    fn push_line(&mut self, nick: String, text: String) {
        if self.lines.len() == MAX_LINES {
            self.lines.remove(0);
        }
        self.lines.push((nick, text));
    }

    /// The host's list of guests; a right click offers a keyshare.
    fn show_participants(&self, ui: &mut egui::Ui) {
        let Some(host) = &self.host else {
            return;
        };
        let own_id = host.room.session_id(&self.client.session());
        let guests: Vec<Participant> = host
            .room
            .participants()
            .into_iter()
            .filter(|participant| Some(participant.id) != own_id)
            .collect();
        ui.separator();
        ui.label(format!(
            "Connected ({}), right-click for a keyshare:",
            guests.len()
        ));
        for guest in guests {
            let has_key = guest.has_key || host.keyshare.is_shared(guest.id);
            let offered = host.keyshare.is_offered(guest.id);
            let note = match (has_key, offered) {
                (true, _) => " · has a key",
                (false, true) => " · keyshare offered",
                (false, false) => "",
            };
            let label = ui
                .add(egui::Label::new(format!("{}{note}", guest.nick)).sense(egui::Sense::click()));
            label.context_menu(|ui| {
                let can_offer = !has_key && !offered;
                if ui
                    .add_enabled(can_offer, egui::Button::new("Keyshare"))
                    .on_disabled_hover_text("Already shared or offered")
                    .clicked()
                {
                    host.keyshare.offer(guest.id);
                    ui.close();
                }
            });
        }
    }

    fn show_keyshare_offer(&mut self, ui: &mut egui::Ui) {
        if !self.keyshare_offered {
            return;
        }
        ui.separator();
        ui.label(
            "The host offers a keyshare. Your key is created if needed and stored in .keys; \
             it then opens this share even if the share later requires client auth.",
        );
        ui.horizontal(|ui| {
            if ui.button("Accept keyshare").clicked() {
                self.keyshare_offered = false;
                self.client.accept_keyshare();
            }
            if ui.button("Ignore").clicked() {
                self.keyshare_offered = false;
            }
        });
    }
}
