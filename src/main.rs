mod browser;
mod chat_client;
mod chat_protocol;
mod chat_room;
mod chat_server;
mod client_auth;
mod connection;
mod files;
mod gui;
mod keyshare;
mod keystore;
mod listing;
mod page;
mod password_guard;
mod password_prompt;
#[cfg(test)]
mod privacy_tests;
mod remote;
mod server;
mod share;
mod tor;
mod tor_control;
mod transfer;
mod upload;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};

use crate::browser::Browser;
use crate::connection::{Connection, ConnectionRequest};
use crate::keystore::KeyStore;
use crate::share::{Share, ShareOptions};

#[derive(Parser)]
#[command(
    name = "onionshare",
    version,
    about = "Share and browse directories over Tor",
    long_about = "Share and browse directories over Tor.\n\n\
                  Without a command the graphical interface opens; \
                  `serve` and `browse` work in the terminal."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Share a directory as a Tor onion service, in the terminal (public by default)
    Serve {
        /// The directory to share
        directory: PathBuf,
        /// Let visitors upload files into the shared directory
        #[arg(long)]
        upload: bool,
        /// Offer a chat for everyone connected; nothing is stored
        #[arg(long)]
        chat: bool,
        /// Ask for a password that visitors must enter
        #[arg(long)]
        password: bool,
        /// Also require a Tor client auth key (asymmetric); the strictest option
        #[arg(long)]
        client_auth: bool,
    },
    /// Terminal file browser for a directory behind an address
    Browse {
        /// Address of the directory, e.g. http://….onion/ or https://example.org/files/
        url: String,
        /// Private client auth key (base32) of a protected .onion address
        #[arg(long)]
        key: Option<String>,
        /// Use an existing Tor SOCKS port instead of starting Tor, e.g. 127.0.0.1:9050
        #[arg(long)]
        socks: Option<SocketAddr>,
        /// Fetch regular domains over Tor too
        #[arg(long)]
        tor: bool,
        /// Download directory (default: current directory)
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Your name in the chat
        #[arg(long, default_value = chat_protocol::DEFAULT_NICK)]
        nick: String,
    },
}

fn main() -> Result<()> {
    let command = Cli::parse().command;
    let keys = KeyStore::beside_program()?;
    match command {
        None => gui::run(keys),
        Some(Command::Serve {
            directory,
            upload,
            chat,
            password,
            client_auth,
        }) => {
            let password = password
                .then(password_prompt::ask_new_password)
                .transpose()?;
            let options = ShareOptions {
                client_auth,
                allow_upload: upload,
                chat,
                password,
                chat_observer: Some(Box::new(|message| {
                    println!("[chat] {}: {}", message.nick, message.text);
                })),
                keys,
            };
            serve(&directory, options)
        }
        Some(Command::Browse {
            url,
            key,
            socks,
            tor,
            out,
            nick,
        }) => {
            let request = ConnectionRequest {
                address: &url,
                key: key.as_deref(),
                socks,
                force_tor: tor,
                keys: &keys,
            };
            browse(&request, out, nick)
        }
    }
}

fn serve(directory: &Path, options: ShareOptions) -> Result<()> {
    let share = Share::start(directory, options, &mut |line| eprintln!("{line}"))?;
    println!();
    println!("Directory: {}", share.root.display());
    println!("Address:   {}", share.address);
    if share.password_protected {
        println!("Password:  required (tell it to your visitors separately)");
    }
    if let Some(key) = &share.private_key {
        println!("Private key (client auth): {key}");
    }
    if !share.password_protected && share.private_key.is_none() {
        println!("Public: anyone who knows the address can download everything.");
    }
    if share.allow_upload {
        println!("Uploads:   allowed, into the shared directory");
    }
    if share.guest_keys > 0 {
        println!(
            "Guests:    {} with keys from earlier keyshares",
            share.guest_keys
        );
    }
    if share.chat {
        println!("Chat:      {}.chat/ (messages appear here)", share.address);
    }
    println!();
    println!("Open with:");
    println!("  {}", share.browse_command());
    if share.private_key.is_some() {
        println!("or open the address in Tor Browser and enter the key.");
    }
    println!();
    println!("It can take a minute or two until the address is reachable.");
    println!("Stop with Ctrl+C.");

    share.wait_for_interrupt()?;
    share.stop()?;
    eprintln!("Share stopped.");
    Ok(())
}

fn browse(request: &ConnectionRequest, out: Option<PathBuf>, nick: String) -> Result<()> {
    let download_dir = match out {
        Some(directory) => directory,
        None => std::env::current_dir()?,
    };
    if !download_dir.is_dir() {
        bail!(
            "Download directory {} does not exist",
            download_dir.display()
        );
    }
    let connection = Connection::open(request, &mut |line| eprintln!("{line}"))?;
    let browser = Browser::new(
        connection.client.clone(),
        connection.root.clone(),
        download_dir,
        nick,
        request.keys.clone(),
    );
    let result = ratatui::run(|terminal| browser.run(terminal));
    drop(connection);
    result
}
