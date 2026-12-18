//! What bdag remembers between runs.
//!
//! `$XDG_STATE_HOME/bdag/state.toml` holds the pane layout (`[layout]`), and
//! per environment the screen, the asset view, filters, folded graph
//! clusters and the selected asset (`[sessions.<env>]`), plus whether the
//! first-run tip was shown.
//!
//! Each part is written by reading the file, changing its own table and
//! writing it back, so the parts never overwrite each other.

use std::collections::BTreeMap;
use std::path::Path;

use bdag_assistant_models::{Screen, Target};
use bdag_theme::Tone;
use serde::{Deserialize, Serialize};

use crate::keymap::Action;
use crate::panes::{LegacyPanes, PaneId};
use crate::state::{App, AssetView};

/// The whole state file.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StateFile {
    /// Window layout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<bmux_tui_components::panel_layout::PanelSnapshot<PaneId>>,
    /// Window state saved by earlier versions (read once, then replaced by
    /// `layout`).
    #[serde(skip_serializing_if = "LegacyPanes::is_empty")]
    pub panes: LegacyPanes,
    /// Where each environment was left.
    pub sessions: BTreeMap<String, Session>,
    /// The first-run tip has been shown.
    pub tip_shown: bool,
    /// The assistant's model and reasoning effort.
    pub assistant: crate::assistant_pick::Remembered,
    /// Filters saved from the app, shared by every environment.
    pub filters: Vec<crate::saved_filters::StoredFilter>,
}

/// Where one environment was left.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// The screen.
    pub tab: Option<Screen>,
    /// The assets tab showed the graph.
    pub graph: bool,
    /// The asset selection filter.
    pub asset_filter: String,
    /// The selected asset (slash-joined key).
    pub asset: Option<String>,
    /// The runs filter.
    pub runs_filter: String,
    /// The automation filter.
    pub automation_filter: String,
    /// Asset filters used lately, newest first.
    pub recent_asset_filters: Vec<String>,
    /// Runs filters used lately, newest first.
    pub recent_run_filters: Vec<String>,
    /// Folded graph clusters.
    pub folded: Vec<Fold>,
    /// The graph was left with nothing selected.
    pub deselected: bool,
    /// Where the graph's camera was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<bmux_tui_components::plane::PlaneCamera>,
}

/// A folded cluster: a code location, or a group within one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fold {
    /// The code location.
    pub location: String,
    /// The group (`None`: the whole location).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl Fold {
    fn of(cluster: &bdag_graph::Cluster) -> Self {
        match cluster {
            bdag_graph::Cluster::Location(location) => Self {
                location: location.clone(),
                group: None,
            },
            bdag_graph::Cluster::Group { location, name } => Self {
                location: location.clone(),
                group: Some(name.clone()),
            },
        }
    }

    fn cluster(&self) -> bdag_graph::Cluster {
        self.group.as_ref().map_or_else(
            || bdag_graph::Cluster::Location(self.location.clone()),
            |name| bdag_graph::Cluster::Group {
                location: self.location.clone(),
                name: name.clone(),
            },
        )
    }
}

/// Read the state file (empty when missing or unreadable).
#[must_use]
pub fn read(path: &Path) -> StateFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

/// Change the state file (best effort).
pub fn update(path: &Path, change: impl FnOnce(&mut StateFile)) {
    let mut file = read(path);
    change(&mut file);
    if let Ok(text) = toml::to_string(&file) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, text);
    }
}

impl App {
    /// Where this environment is now.
    #[must_use]
    pub fn session(&self) -> Session {
        Session {
            tab: Some(self.tab),
            graph: self.assets.view == AssetView::Graph,
            asset_filter: self.assets.filter.value().to_owned(),
            asset: self
                .selected_asset()
                .map(bdag_client::models::AssetKey::to_slash),
            runs_filter: self.runs.filter.value().to_owned(),
            automation_filter: self.automation.filter.value().to_owned(),
            recent_asset_filters: self.recent_asset_filters.clone(),
            recent_run_filters: self.recent_run_filters.clone(),
            folded: self.assets.graph.folded.iter().map(Fold::of).collect(),
            deselected: self.assets.graph.deselected,
            // The camera's destination; never shown this run, the saved one.
            camera: if self.assets.graph.layout.is_some() {
                Some(self.assets.graph.plane.target())
            } else {
                self.assets.graph.saved_camera
            },
        }
    }

    /// Remember where this environment is (when state is saved at all).
    /// Before the asset graph has loaded, the selected asset and the camera
    /// are not known yet, so the saved ones are kept.
    pub fn save_session(&mut self) {
        let Some(path) = self.panes.state_file.clone() else {
            return;
        };
        let (env, mut session) = (self.env_name.clone(), self.session());
        let loaded = self.graph().is_some() && self.pending_open.is_none();
        update(&path, |file| {
            if !loaded && let Some(old) = file.sessions.get(&env) {
                session.asset.clone_from(&old.asset);
                session.camera = old.camera;
                session.deselected = old.deselected;
            }
            file.sessions.insert(env, session.clone());
        });
        self.saved_session = Some(session);
    }

    /// Save the session if it changed since it was last saved (once the
    /// asset graph is in, so a half-loaded start never overwrites it).
    pub fn save_session_if_changed(&mut self) {
        if self.panes.state_file.is_none() || self.graph().is_none() || self.pending_open.is_some()
        {
            return;
        }
        if self.saved_session.as_ref() != Some(&self.session()) {
            self.save_session();
        }
    }

    /// Go back to where this environment was left, unless the command line
    /// asked for somewhere else. The asset is selected once the graph loads.
    pub fn restore_session(&mut self, session: &Session) {
        if let Some(tab) = session.tab {
            self.tab = tab;
        }
        if session.graph {
            self.assets.view = AssetView::Graph;
        }
        self.assets.filter.set(&session.asset_filter);
        self.runs.filter.set(&session.runs_filter);
        self.automation.filter.set(&session.automation_filter);
        self.recent_asset_filters
            .clone_from(&session.recent_asset_filters);
        self.recent_run_filters
            .clone_from(&session.recent_run_filters);
        self.assets.graph.folded = session.folded.iter().map(Fold::cluster).collect();
        self.assets.graph.saved_camera = session
            .camera
            .filter(|c| c.x.is_finite() && c.y.is_finite() && c.zoom.is_finite() && c.zoom > 0.0);
        if self.pending_open.is_none()
            && self.tab == Screen::Assets
            && let Some(key) = &session.asset
        {
            self.pending_open = Some(Target::Asset { key: key.clone() });
        }
        self.assets.graph.deselected = session.deselected;
    }

    /// On a first run, point at help and the command palette (once).
    pub fn first_run_tip(&mut self, shown: bool) {
        let Some(path) = self.panes.state_file.clone() else {
            return;
        };
        if shown {
            return;
        }
        let keys: Vec<String> = [
            (Action::Help, "help"),
            (Action::Palette, "every command"),
            (Action::ToggleGraph, "the lineage graph"),
        ]
        .into_iter()
        .filter_map(|(action, what)| self.keymap.key(action).map(|k| format!("{k} {what}")))
        .collect();
        if !keys.is_empty() {
            self.toast(
                Tone::Info,
                format!("Welcome to bdag · {}", keys.join(" · ")),
            );
        }
        update(&path, |file| file.tip_shown = true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_of_the_file_keep_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.toml");
        update(&path, |f| {
            f.sessions.insert(
                "staging".to_owned(),
                Session {
                    tab: Some(Screen::Runs),
                    folded: vec![Fold {
                        location: "analytics".to_owned(),
                        group: Some("sales".to_owned()),
                    }],
                    ..Session::default()
                },
            );
        });
        let panes = crate::panes::Panes::new(Some(path.clone()));
        let _ = panes.layout.borrow_mut().close(&PaneId::Sidebar);
        panes.save();
        let file = read(&path);
        assert_eq!(file.sessions["staging"].tab, Some(Screen::Runs));
        assert_eq!(
            file.sessions["staging"].folded[0].group.as_deref(),
            Some("sales")
        );
        assert!(crate::panes::Panes::restored(&file, None).is_closed(PaneId::Sidebar));
    }
}
