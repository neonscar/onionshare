mod browse_tab;
mod chat_panel;
mod circuit_window;
mod share_tab;

use anyhow::{Result, anyhow};
use eframe::egui::{self, RichText};

use crate::keystore::KeyStore;
use crate::share::PROGRAM;

use browse_tab::BrowseTab;
use share_tab::ShareTab;

const WINDOW_SIZE: [f32; 2] = [780.0, 580.0];
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Share,
    Browse,
}

/// Graphical interface for both modes, one tab each.
struct GuiApp {
    tab: Tab,
    share: ShareTab,
    browse: BrowseTab,
}

pub fn run(keys: KeyStore) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(WINDOW_SIZE)
            .with_title(format!("OnionShare {VERSION}")),
        ..Default::default()
    };
    eframe::run_native(
        "onionshare",
        options,
        Box::new(|creation| {
            Ok(Box::new(GuiApp {
                tab: Tab::Browse,
                share: ShareTab::new(creation.egui_ctx.clone(), keys.clone()),
                browse: BrowseTab::new(creation.egui_ctx.clone(), keys),
            }))
        }),
    )
    .map_err(|error| {
        anyhow!(
            "The graphical interface could not start: {error}\n\
             In the terminal use `{PROGRAM} serve` and `{PROGRAM} browse`, \
             see `{PROGRAM} --help`."
        )
    })
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.share.poll();
        self.browse.poll();
        egui::Panel::bottom("version").show(ui, |ui| {
            ui.label(
                RichText::new(format!("onionshare {VERSION}"))
                    .weak()
                    .small(),
            );
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Browse, "Browse");
                ui.selectable_value(&mut self.tab, Tab::Share, "Share");
            });
            ui.separator();
            match self.tab {
                Tab::Browse => self.browse.show(ui),
                Tab::Share => self.share.show(ui),
            }
        });
    }
}
