use std::io::{self, Write};

use anyhow::{Result, bail};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal;

/// Asks twice for a password without showing it.
pub fn ask_new_password() -> Result<String> {
    let password = read_hidden("Password: ")?;
    if read_hidden("Repeat password: ")? != password {
        bail!("The passwords do not match");
    }
    Ok(password)
}

fn read_hidden(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    io::stderr().flush()?;
    terminal::enable_raw_mode()?;
    let typed = read_until_enter();
    // Restore the terminal even when reading failed
    let restored = terminal::disable_raw_mode();
    eprintln!();
    restored?;
    typed
}

fn read_until_enter() -> Result<String> {
    let mut text = String::new();
    loop {
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Enter => return Ok(text),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                bail!("Cancelled")
            }
            KeyCode::Char(character) => text.push(character),
            KeyCode::Backspace => {
                text.pop();
            }
            _ => {}
        }
    }
}
