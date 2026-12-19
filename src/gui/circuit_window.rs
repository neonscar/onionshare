use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui::{self, Color32, RichText};

use crate::tor_control::{Circuit, TorControl};

type CircuitResult = Result<Vec<Circuit>, String>;

/// A window with the Tor circuits of one tor process: entry, middle and end with countries.
pub struct CircuitWindow {
    control: TorControl,
    open: bool,
    loading: Option<Receiver<CircuitResult>>,
    result: Option<CircuitResult>,
}

impl CircuitWindow {
    pub fn new(control: TorControl) -> Self {
        CircuitWindow {
            control,
            open: false,
            loading: None,
            result: None,
        }
    }

    /// The button that opens the window and loads the circuits.
    pub fn button(&mut self, ui: &mut egui::Ui) {
        if ui
            .button("Tor circuits")
            .on_hover_text("Shows the relays of the Tor connection and their countries")
            .clicked()
        {
            self.open = true;
            self.refresh(ui.ctx());
        }
    }

    pub fn show(&mut self, context: &egui::Context) {
        if let Some(result) = self
            .loading
            .as_ref()
            .and_then(|events| events.try_recv().ok())
        {
            self.result = Some(result);
            self.loading = None;
        }
        let mut open = self.open;
        let mut refresh = false;
        egui::Window::new("Tor circuits")
            .open(&mut open)
            .default_width(520.0)
            .show(context, |ui| {
                ui.horizontal(|ui| {
                    refresh = ui.button("Refresh").clicked();
                    if self.loading.is_some() {
                        ui.spinner();
                    }
                });
                ui.label(
                    RichText::new(
                        "Countries come from Tor's GeoIP data and are not always exact. \
                         Each visitor gets its own rendezvous circuit.",
                    )
                    .weak(),
                );
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| match &self.result {
                    None => {}
                    Some(Err(error)) => {
                        ui.colored_label(Color32::RED, error);
                    }
                    Some(Ok(circuits)) if circuits.is_empty() => {
                        ui.label("No circuit carries the connection right now.");
                    }
                    Some(Ok(circuits)) => {
                        for circuit in circuits {
                            show_circuit(ui, circuit);
                        }
                    }
                });
            });
        self.open = open;
        if refresh {
            self.refresh(context);
        }
    }

    fn refresh(&mut self, context: &egui::Context) {
        if self.loading.is_some() {
            return;
        }
        let (sender, events) = mpsc::channel();
        let control = self.control.clone();
        let context = context.clone();
        thread::spawn(move || {
            let result = control.circuits().map_err(|error| format!("{error:#}"));
            // Fails only when the window was closed meanwhile
            let _ = sender.send(result);
            context.request_repaint();
        });
        self.loading = Some(events);
    }
}

fn show_circuit(ui: &mut egui::Ui, circuit: &Circuit) {
    ui.label(RichText::new(format!("{} · #{}", circuit.describe(), circuit.id)).strong());
    egui::Grid::new(("circuit", &circuit.id))
        .striped(true)
        .num_columns(4)
        .show(ui, |ui| {
            for (index, hop) in circuit.hops.iter().enumerate() {
                ui.label(circuit.role(index));
                ui.label(hop.country.as_deref().unwrap_or("?"));
                ui.label(&hop.nickname);
                ui.label(RichText::new(hop.address.as_deref().unwrap_or("")).monospace());
                ui.end_row();
            }
        });
    ui.add_space(6.0);
}
