use std::io::Stdout;

use tui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    Frame,
};

use crate::app::App;

/// Below this width the hosts and config panes stack vertically and the help
/// box moves into the footer, so host names get the full terminal width.
const NARROW_WIDTH: u16 = 100;
/// Below this height rows drop their spacing and outer margins shrink.
const SHORT_HEIGHT: u16 = 30;

pub struct AppLayout {
    pub groups_area: Rect,
    /// `None` when narrow; the footer shows the help hint instead
    pub help_area: Option<Rect>,
    pub hosts_area: Rect,
    /// `None` when stacked and the shortcuts panel takes its place
    pub config_area: Option<Rect>,
    pub shortcuts_area: Option<Rect>,
    pub version_area: Rect,
    /// Render host rows without blank spacing lines
    pub dense: bool,
}

/// Width of the top-right help box (`"'?' Show help"` + 2 border cols).
const HELP_BOX_WIDTH: u16 = 15;

pub fn create_layout(app: &App, frame: &mut Frame<CrosstermBackend<Stdout>>) -> AppLayout {
    let size = frame.size();
    let narrow = size.width < NARROW_WIDTH;
    let short = size.height < SHORT_HEIGHT;

    let base_chunk = Layout::default()
        .direction(Direction::Vertical)
        .vertical_margin(u16::from(!short))
        .horizontal_margin(if narrow { 1 } else { 4 })
        .constraints(
            [
                Constraint::Length(3),
                Constraint::Min(6),
                Constraint::Length(1),
            ]
            .as_ref(),
        )
        .split(size);

    let (groups_area, help_area) = if narrow {
        (base_chunk[0], None)
    } else {
        let chunks_top = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(
                [
                    Constraint::Min(0),
                    Constraint::Length(2),
                    Constraint::Length(HELP_BOX_WIDTH),
                ]
                .as_ref(),
            )
            .split(base_chunk[0]);
        (chunks_top[0], Some(chunks_top[2]))
    };

    let gap = u16::from(!short);
    let inner_width = base_chunk[1].width;
    let inner_height = base_chunk[1].height.saturating_sub(gap.saturating_mul(2));

    let (chunks_bot, config_area, shortcuts_area) = match (narrow, app.show_help) {
        (false, false) => {
            let usable = inner_width.saturating_sub(2);
            let left = usable / 2;
            let right = usable - left;
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .vertical_margin(gap)
                .constraints([
                    Constraint::Length(left),
                    Constraint::Length(2),
                    Constraint::Length(right),
                ])
                .split(base_chunk[1]);
            (chunks[0], Some(chunks[2]), None)
        }
        (false, true) => {
            let usable = inner_width.saturating_sub(4);
            let hosts = (u32::from(usable) * 40 / 100) as u16;
            let config = (u32::from(usable) * 30 / 100) as u16;
            let shortcuts = usable.saturating_sub(hosts + config);
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .vertical_margin(gap)
                .constraints([
                    Constraint::Length(hosts),
                    Constraint::Length(2),
                    Constraint::Length(config),
                    Constraint::Length(2),
                    Constraint::Length(shortcuts),
                ])
                .split(base_chunk[1]);
            (chunks[0], Some(chunks[2]), Some(chunks[4]))
        }
        // Stacked: the shortcuts panel replaces the config pane
        (true, show_help) => {
            let usable = inner_height.saturating_sub(gap);
            let hosts = (u32::from(usable) * 60 / 100) as u16;
            let bottom = usable.saturating_sub(hosts);
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .vertical_margin(gap)
                .constraints([
                    Constraint::Length(hosts),
                    Constraint::Length(gap),
                    Constraint::Length(bottom),
                ])
                .split(base_chunk[1]);
            if show_help {
                (chunks[0], None, Some(chunks[2]))
            } else {
                (chunks[0], Some(chunks[2]), None)
            }
        }
    };

    AppLayout {
        groups_area,
        help_area,
        hosts_area: chunks_bot,
        config_area,
        shortcuts_area,
        version_area: base_chunk[2],
        dense: narrow || short,
    }
}
