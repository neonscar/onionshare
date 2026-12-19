use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};
use reqwest::Url;

use crate::chat_client::{ChatClient, ChatEvent};
use crate::chat_protocol::CHAT_PATH;
use crate::keystore::KeyStore;
use crate::listing::Entry;
use crate::remote::{FetchError, RemoteClient};
use crate::transfer::{self, TransferEvent};

const TICK: Duration = Duration::from_millis(100);
const HELP: &str = "↑/↓ select · Enter open/download · ← back · r reload · q quit";
const MAX_CHAT_LINES: usize = 500;

enum BrowserEvent {
    Transfer(TransferEvent),
    Chat(ChatEvent),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    Password,
    UploadPath,
}

struct Prompt {
    kind: PromptKind,
    text: String,
}

/// Terminal file browser for a remote directory listing, with upload and chat where offered.
pub struct Browser {
    client: RemoteClient,
    root: Url,
    current: Url,
    entries: Vec<Entry>,
    list_state: ListState,
    download_dir: PathBuf,
    nick: String,
    status: String,
    prompt: Option<Prompt>,
    upload_allowed: bool,
    chat_available: bool,
    chat: Option<ChatClient>,
    keys: KeyStore,
    keyshare_offered: bool,
    chat_lines: Vec<String>,
    chat_view: bool,
    chat_input: String,
    events: Receiver<BrowserEvent>,
    event_sender: Sender<BrowserEvent>,
    active_transfers: usize,
    reload_requested: bool,
    quit_requested: bool,
    quit: bool,
}

impl Browser {
    pub fn new(
        client: RemoteClient,
        root: Url,
        download_dir: PathBuf,
        nick: String,
        keys: KeyStore,
    ) -> Self {
        let (event_sender, events) = mpsc::channel();
        Browser {
            client,
            current: root.clone(),
            root,
            entries: Vec::new(),
            list_state: ListState::default(),
            download_dir,
            nick,
            status: String::new(),
            prompt: None,
            upload_allowed: false,
            chat_available: false,
            chat: None,
            keys,
            keyshare_offered: false,
            chat_lines: Vec::new(),
            chat_view: false,
            chat_input: String::new(),
            events,
            event_sender,
            active_transfers: 0,
            reload_requested: false,
            quit_requested: false,
            quit: false,
        }
    }

    pub fn run(mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        self.load(terminal, None)?;
        while !self.quit {
            self.receive_events();
            if std::mem::take(&mut self.reload_requested) {
                let selected = self.selected().map(|entry| entry.url.clone());
                self.load(terminal, selected.as_ref())?;
            }
            terminal.draw(|frame| self.draw(frame))?;
            if !event::poll(TICK)? {
                continue;
            }
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                self.handle_key(key, terminal)?;
            }
        }
        Ok(())
    }

    /// Fetches the current directory; `select` names the entry to highlight afterwards.
    fn load(&mut self, terminal: &mut DefaultTerminal, select: Option<&Url>) -> Result<()> {
        self.status = format!("Loading {} ...", self.current);
        terminal.draw(|frame| self.draw(frame))?;
        match self.client.list(&self.current) {
            Ok(listing) => {
                self.status = format!("{} entries", listing.entries.len());
                let index = select
                    .and_then(|url| listing.entries.iter().position(|entry| &entry.url == url))
                    .unwrap_or(0);
                self.list_state
                    .select((!listing.entries.is_empty()).then_some(index));
                self.entries = listing.entries;
                self.upload_allowed = listing.upload;
                self.chat_available = listing.chat;
            }
            Err(FetchError::Unauthorized) => {
                self.status = "Enter the password, Enter confirms, Esc cancels".to_owned();
                self.prompt = Some(Prompt {
                    kind: PromptKind::Password,
                    text: String::new(),
                });
            }
            Err(error) => self.status = format!("Error: {error}"),
        }
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> Result<()> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return Ok(());
        }
        if self.prompt.is_some() {
            return self.handle_prompt_key(key, terminal);
        }
        if self.chat_view {
            self.handle_chat_key(key);
            return Ok(());
        }
        if !matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
            self.quit_requested = false;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.request_quit(),
            KeyCode::Up | KeyCode::Char('k') => self.list_state.select_previous(),
            KeyCode::Down | KeyCode::Char('j') => self.list_state.select_next(),
            KeyCode::Home | KeyCode::Char('g') => self.list_state.select_first(),
            KeyCode::End | KeyCode::Char('G') => self.list_state.select_last(),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open_selected(terminal)?,
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => self.go_up(terminal)?,
            KeyCode::Char('r') => self.reload_requested = true,
            KeyCode::Char('u') if self.upload_allowed => {
                self.status = "Path of the file to upload, Enter confirms, Esc cancels".to_owned();
                self.prompt = Some(Prompt {
                    kind: PromptKind::UploadPath,
                    text: format!("{}/", self.download_dir.display()),
                });
            }
            KeyCode::Char('c') if self.chat_available => self.open_chat(),
            _ => {}
        }
        Ok(())
    }

    fn handle_prompt_key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> Result<()> {
        let Some(prompt) = self.prompt.as_mut() else {
            return Ok(());
        };
        match key.code {
            KeyCode::Char(character) => prompt.text.push(character),
            KeyCode::Backspace => {
                prompt.text.pop();
            }
            KeyCode::Esc => {
                self.prompt = None;
                self.status = "Cancelled".to_owned();
            }
            KeyCode::Enter => {
                let Some(prompt) = self.prompt.take() else {
                    return Ok(());
                };
                match prompt.kind {
                    PromptKind::Password => {
                        self.client.set_password(prompt.text);
                        self.load(terminal, None)?;
                    }
                    PromptKind::UploadPath => self.start_upload(&prompt.text),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_chat_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.chat_view = false,
            KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(chat) = &self.chat
                    && self.keyshare_offered
                {
                    self.keyshare_offered = false;
                    chat.accept_keyshare();
                    self.push_chat_line("Exchanging keys with the host ...".to_owned());
                }
            }
            KeyCode::Char(character) => self.chat_input.push(character),
            KeyCode::Backspace => {
                self.chat_input.pop();
            }
            KeyCode::Enter => {
                let text = std::mem::take(&mut self.chat_input);
                if let Some(chat) = &self.chat
                    && !text.trim().is_empty()
                {
                    chat.send(&self.nick, &text);
                }
            }
            _ => {}
        }
    }

    fn open_chat(&mut self) {
        self.chat_view = true;
        if self.chat.is_some() {
            return;
        }
        let Ok(url) = self.root.join(CHAT_PATH) else {
            return;
        };
        let sender = self.event_sender.clone();
        self.chat = Some(ChatClient::start(
            self.client.clone(),
            url,
            &self.nick,
            self.keys.clone(),
            move |event| {
                // Sends fail only after the browser has quit
                let _ = sender.send(BrowserEvent::Chat(event));
            },
        ));
        self.chat_lines
            .push(format!("Joined as {}. Nothing is stored.", self.nick));
    }

    fn request_quit(&mut self) {
        if self.active_transfers == 0 || self.quit_requested {
            self.quit = true;
            return;
        }
        self.quit_requested = true;
        self.status = "Transfers are still running, press q again to cancel them".to_owned();
    }

    fn selected(&self) -> Option<&Entry> {
        self.list_state
            .selected()
            .and_then(|index| self.entries.get(index))
    }

    fn open_selected(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let Some(entry) = self.selected().cloned() else {
            return Ok(());
        };
        if entry.is_dir {
            self.current = entry.url;
            return self.load(terminal, None);
        }
        self.start_download(entry);
        Ok(())
    }

    fn go_up(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        // The shared root is the top; paths above it are not part of the share
        if self.current.path().len() <= self.root.path().len() {
            return Ok(());
        }
        let Ok(parent) = self.current.join("../") else {
            return Ok(());
        };
        let previous = std::mem::replace(&mut self.current, parent);
        self.load(terminal, Some(&previous))
    }

    fn transfer_reporter(&self) -> impl Fn(TransferEvent) + Send + 'static {
        let sender = self.event_sender.clone();
        move |event| {
            // Sends fail only after the browser has quit, when nobody needs the progress
            let _ = sender.send(BrowserEvent::Transfer(event));
        }
    }

    fn start_download(&mut self, entry: Entry) {
        self.active_transfers += 1;
        self.status = format!("Starting download of {} ...", entry.name);
        let report = self.transfer_reporter();
        transfer::spawn_download(
            self.client.clone(),
            entry,
            self.download_dir.clone(),
            report,
        );
    }

    fn start_upload(&mut self, text: &str) {
        let path = expand_home(text.trim());
        if !path.is_file() {
            self.status = format!("{} is not a file", path.display());
            return;
        }
        self.active_transfers += 1;
        self.status = format!("Uploading {} ...", path.display());
        let report = self.transfer_reporter();
        transfer::spawn_upload(self.client.clone(), path, self.current.clone(), report);
    }

    fn receive_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                BrowserEvent::Transfer(event) => {
                    match &event {
                        TransferEvent::Finished { .. } => self.active_transfers -= 1,
                        TransferEvent::Uploaded { result, .. } => {
                            self.active_transfers -= 1;
                            self.reload_requested = result.is_ok();
                        }
                        TransferEvent::Progress { .. } => {}
                    }
                    self.status = event.describe();
                }
                BrowserEvent::Chat(ChatEvent::Message(message)) => {
                    self.push_chat_line(format!("{}: {}", message.nick, message.text));
                    if !self.chat_view {
                        self.status =
                            format!("New chat message from {} (c opens the chat)", message.nick);
                    }
                }
                BrowserEvent::Chat(ChatEvent::Error(error)) => self.status = error,
                BrowserEvent::Chat(ChatEvent::KeyshareOffered) => {
                    self.keyshare_offered = true;
                    let offer = "The host offers a keyshare: Ctrl+K accepts. Your key then \
                                 opens this share even if it later requires client auth.";
                    self.push_chat_line(offer.to_owned());
                    if !self.chat_view {
                        self.status = "The host offers a keyshare (c opens the chat)".to_owned();
                    }
                }
                BrowserEvent::Chat(ChatEvent::KeyshareDone(result)) => {
                    let line = match result {
                        Ok(()) => "Keys exchanged. Your key is stored in .keys.".to_owned(),
                        Err(error) => error,
                    };
                    self.push_chat_line(line);
                }
            }
        }
    }

    fn push_chat_line(&mut self, line: String) {
        if self.chat_lines.len() == MAX_CHAT_LINES {
            self.chat_lines.remove(0);
        }
        self.chat_lines.push(line);
    }

    fn help(&self) -> String {
        if self.chat_view {
            let keyshare = if self.keyshare_offered {
                " · Ctrl+K accept keyshare"
            } else {
                ""
            };
            return format!("Type a message · Enter send · Esc back to the files{keyshare}");
        }
        let mut help = HELP.to_owned();
        if self.upload_allowed {
            help.push_str(" · u upload");
        }
        if self.chat_available {
            help.push_str(" · c chat");
        }
        help
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [header, body, status, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        frame.render_widget(Paragraph::new(self.current.as_str()).bold(), header);
        if self.chat_view {
            self.draw_chat(frame, body);
        } else {
            self.draw_files(frame, body);
        }

        let status_line = match (&self.prompt, self.chat_view) {
            (Some(prompt), _) if prompt.kind == PromptKind::Password => Line::from(format!(
                "Password: {}",
                "*".repeat(prompt.text.chars().count())
            )),
            (Some(prompt), _) => Line::from(format!("Upload: {}", prompt.text)),
            (None, true) => Line::from(format!("{}> {}", self.nick, self.chat_input)),
            (None, false) => Line::from(self.status.as_str()),
        };
        frame.render_widget(Paragraph::new(status_line), status);
        frame.render_widget(
            Paragraph::new(format!(
                "{} · Saving to: {}",
                self.help(),
                self.download_dir.display()
            ))
            .dim(),
            help,
        );
    }

    fn draw_files(&mut self, frame: &mut Frame, area: ratatui::layout::Rect) {
        let items: Vec<ListItem> = self
            .entries
            .iter()
            .map(|entry| {
                if entry.is_dir {
                    ListItem::new(format!("{}/", entry.name))
                        .style(Style::new().fg(Color::Blue).bold())
                } else {
                    ListItem::new(entry.name.as_str())
                }
            })
            .collect();
        let list = List::new(items)
            .block(Block::bordered().title(" Files "))
            .highlight_style(Style::new().reversed())
            .highlight_symbol("> ");
        frame.render_stateful_widget(list, area, &mut self.list_state);
    }

    fn draw_chat(&self, frame: &mut Frame, area: ratatui::layout::Rect) {
        // Show the newest lines that fit; the border takes two rows
        let visible = usize::from(area.height.saturating_sub(2));
        let skip = self.chat_lines.len().saturating_sub(visible);
        let lines: Vec<Line> = self
            .chat_lines
            .iter()
            .skip(skip)
            .map(|line| Line::from(line.as_str()))
            .collect();
        let chat = Paragraph::new(lines)
            .block(Block::bordered().title(" Chat "))
            .wrap(Wrap { trim: false });
        frame.render_widget(chat, area);
    }
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}
