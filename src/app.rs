use anyhow::{format_err, Context, Result};
use std::cell::OnceCell;
use std::fs;
use tui::text::Spans;
use tui::widgets::TableState;
use unicode_width::UnicodeWidthStr;

use crate::{
    database::FileDatabase,
    searcher::{rank_matches, Searcher},
    ssh_config_store::{SshConfigStore, SshGroup, SshGroupItem, RECENTS_GROUP},
};

const DEFAULT_HALF_PAGE_SIZE: usize = 10;

pub enum ConfigDisplayMode {
    Global,
    Selected,
}

pub enum AppState {
    Searching,
    Normal,
}

pub struct App {
    pub state: AppState,
    pub searcher: Searcher,
    pub selected_group: usize,
    pub host_state: TableState,
    /// First visible row of the hosts table; tracked here because
    /// `TableState::offset` is private in tui 0.19.
    pub hosts_offset: usize,
    pub scs: SshConfigStore,
    pub config_display_mode: ConfigDisplayMode,
    pub should_quit: bool,
    pub should_spawn_ssh: bool,
    pub should_copy_ssh_key: bool,
    pub should_copy_files: bool,

    pub config_paragraph_offset: u16,
    /// Host rows visible in the hosts table at the last draw
    pub hosts_visible_rows: usize,
    pub db: FileDatabase,
    pub show_help: bool,
    pub pending_g: bool,
    /// In search, `true` once Esc moved focus from the query to the results,
    /// where vim keys navigate instead of typing
    pub search_browsing: bool,

    /// `(group index, item index)` pairs of the current search results.
    /// Recomputed only when the query changes, so rendering never re-runs the
    /// fuzzy search.
    search_matches: Vec<(usize, usize)>,
    /// Widest display group name across `search_matches`, cached when the query
    /// changes so rendering does not scan every match on every frame.
    search_max_group_width: u16,
    /// Widest display group name across the `Recents` group, computed once.
    recents_max_group_width: u16,
    /// Group and host selected before entering search, restored when search
    /// exits without a selected result.
    search_origin: (usize, Option<usize>),
    /// Rendered spans for the global config view, built once per session.
    pub global_config_spans: OnceCell<Vec<Spans<'static>>>,
}

impl App {
    pub fn new() -> Result<App> {
        let db = App::create_or_get_db_file()?;
        let scs = SshConfigStore::new(&db)?;

        Ok(App::from_parts(db, scs))
    }

    fn from_parts(db: FileDatabase, scs: SshConfigStore) -> App {
        let recents_max_group_width = scs
            .groups
            .first()
            .filter(|group| group.name == RECENTS_GROUP)
            .map(|group| {
                group
                    .items
                    .iter()
                    .map(|item| item.group().map_or(0, UnicodeWidthStr::width))
                    .max()
                    .unwrap_or(0)
                    .min(usize::from(u16::MAX)) as u16
            })
            .unwrap_or(0);

        App {
            state: AppState::Normal,
            selected_group: 0,
            config_paragraph_offset: 0,
            hosts_visible_rows: 0,
            hosts_offset: 0,
            scs,
            host_state: TableState::default(),
            should_quit: false,
            should_spawn_ssh: false,
            should_copy_ssh_key: false,
            should_copy_files: false,
            config_display_mode: ConfigDisplayMode::Selected,
            db,
            searcher: Searcher::new(),
            show_help: false,
            pending_g: false,
            search_browsing: false,
            search_matches: Vec::new(),
            search_max_group_width: 0,
            recents_max_group_width,
            search_origin: (0, None),
            global_config_spans: OnceCell::new(),
        }
    }

    pub fn create_or_get_db_file() -> Result<FileDatabase> {
        let config_dir =
            dirs::config_dir().ok_or_else(|| format_err!("Could not get config directory"))?;

        let conf_path = config_dir.join("FastSSH");
        let db_path = conf_path.join("db.ron");

        fs::create_dir_all(&conf_path)
            .with_context(|| format_err!("Could not create the config directory"))?;

        FileDatabase::new(&db_path)
    }

    #[inline]
    pub fn get_selected_group(&self) -> Option<&SshGroup> {
        self.scs.groups.get(self.selected_group)
    }

    /// Number of items in the list currently displayed by the hosts table.
    #[inline]
    pub fn items_len(&self) -> usize {
        match self.state {
            AppState::Normal => self
                .get_selected_group()
                .map_or(0, |group| group.items.len()),
            AppState::Searching => self.search_matches.len(),
        }
    }

    #[inline]
    pub fn get_selected_item(&self) -> Option<&SshGroupItem> {
        let index = self.host_state.selected()?;

        match self.state {
            AppState::Normal => self.get_selected_group()?.items.get(index),
            AppState::Searching => {
                let (group_idx, item_idx) = *self.search_matches.get(index)?;
                self.scs.groups.get(group_idx)?.items.get(item_idx)
            }
        }
    }

    /// Items in the visible window `[start, end)` of the current list.
    #[inline]
    pub fn get_items_range(&self, start: usize, end: usize) -> Vec<&SshGroupItem> {
        match self.state {
            AppState::Normal => {
                let items: &[SshGroupItem] = match self.get_selected_group() {
                    Some(group) => &group.items,
                    None => &[],
                };
                items
                    .get(start.min(items.len())..end.min(items.len()))
                    .unwrap_or_default()
                    .iter()
                    .collect()
            }
            AppState::Searching => {
                let len = self.search_matches.len();
                self.search_matches
                    .get(start.min(len)..end.min(len))
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|&(group_idx, item_idx)| {
                        self.scs.groups.get(group_idx)?.items.get(item_idx)
                    })
                    .collect()
            }
        }
    }

    /// Widest group name among the currently displayed cross-group list
    /// (search results or `Recents`), cached to avoid scanning every frame.
    #[inline]
    pub fn max_group_width(&self) -> u16 {
        match self.state {
            AppState::Searching => self.search_max_group_width,
            AppState::Normal
                if self
                    .get_selected_group()
                    .is_some_and(|group| group.name == RECENTS_GROUP) =>
            {
                self.recents_max_group_width
            }
            AppState::Normal => 0,
        }
    }

    #[inline]
    pub fn get_all_items_except_recents(&self) -> Vec<&SshGroupItem> {
        self.scs
            .groups
            .iter()
            .filter(|group| group.name != crate::ssh_config_store::RECENTS_GROUP)
            .flat_map(|group| &group.items)
            .collect()
    }

    pub fn enter_search_mode(&mut self) {
        self.search_origin = (self.selected_group, self.host_state.selected());
        self.state = AppState::Searching;
        self.search_browsing = false;
        self.recompute_search_matches();
        self.host_state.select(Some(0));
        self.hosts_offset = 0;
        self.reset_config_scroll();
    }

    /// Leaves search with the selected result selected in its own group, so
    /// normal-mode actions apply to it; without one, restores the selection
    /// from before the search.
    pub fn exit_search_mode(&mut self) {
        let selected_match = self
            .host_state
            .selected()
            .and_then(|index| self.search_matches.get(index).copied());
        let (group_idx, item_idx) = match selected_match {
            Some((group_idx, item_idx)) => (group_idx, Some(item_idx)),
            None => self.search_origin,
        };

        self.searcher.clear_search();
        self.state = AppState::Normal;
        self.search_matches.clear();
        self.search_max_group_width = 0;
        self.search_browsing = false;
        self.pending_g = false;
        self.selected_group = group_idx;
        self.host_state.select(item_idx);
        // The hosts table scrolls the selection into view on the next draw
        self.hosts_offset = 0;
        self.reset_config_scroll();
    }

    pub fn search_add_char(&mut self, c: char) {
        self.searcher.add_char(c);
        self.on_query_changed();
    }

    pub fn search_del_char(&mut self) {
        self.searcher.del_char();
        self.on_query_changed();
    }

    pub fn search_del_word(&mut self) {
        self.searcher.del_word();
        self.on_query_changed();
    }

    pub fn search_clear(&mut self) {
        self.searcher.clear_search();
        self.on_query_changed();
    }

    /// Re-ranks results and selects the new best match.
    fn on_query_changed(&mut self) {
        self.recompute_search_matches();
        self.host_state.select(Some(0));
        self.hosts_offset = 0;
        self.reset_config_scroll();
    }

    fn recompute_search_matches(&mut self) {
        self.search_matches = if matches!(self.state, AppState::Searching) {
            let now = chrono::offset::Local::now().timestamp();
            rank_matches(self.searcher.search_string(), &self.scs.groups, now)
        } else {
            Vec::new()
        };
        self.search_max_group_width = self
            .search_matches
            .iter()
            .filter_map(|&(group_idx, item_idx)| {
                self.scs.groups.get(group_idx)?.items.get(item_idx)
            })
            .map(|item| item.group().map_or(0, UnicodeWidthStr::width))
            .max()
            .unwrap_or(0)
            .min(usize::from(u16::MAX)) as u16;
    }

    /// Number of hosts matching the current search query.
    #[inline]
    pub fn search_result_count(&self) -> usize {
        self.search_matches.len()
    }

    pub fn clamp_host_selection(&mut self) {
        let items_len = self.items_len();
        if items_len > 0 && self.host_state.selected().unwrap_or(0) >= items_len {
            self.host_state.select(Some(0));
            self.hosts_offset = 0;
        }
    }

    #[inline]
    pub fn reset_config_scroll(&mut self) {
        self.config_paragraph_offset = 0;
    }

    #[inline]
    pub fn change_selected_group(&mut self, rot_right: bool) {
        let items_len = self.scs.groups.len();

        // Guard against empty groups (should never happen in practice due to validation in new())
        if items_len == 0 {
            return;
        }

        let actual_idx = self.selected_group;
        self.selected_group = match rot_right {
            true => (actual_idx + 1) % items_len,
            false => (actual_idx + items_len - 1) % items_len,
        };
        self.host_state.select(Some(0));
        self.hosts_offset = 0;
        self.reset_config_scroll();
    }

    #[inline]
    pub fn change_selected_item(&mut self, rot_right: bool) {
        let items_len = self.items_len();

        if items_len == 0 {
            return;
        }

        let i = match self.host_state.selected() {
            Some(i) => {
                if rot_right {
                    (i + 1) % items_len
                } else {
                    (i + items_len - 1) % items_len
                }
            }
            None => 0,
        };
        self.host_state.select(Some(i));
        self.reset_config_scroll();
    }

    #[inline]
    pub fn select_recents_group(&mut self) {
        if let Some(first_group) = self.scs.groups.first() {
            if first_group.name == crate::ssh_config_store::RECENTS_GROUP {
                self.selected_group = 0;
                self.host_state.select(Some(0));
                self.hosts_offset = 0;
                self.reset_config_scroll();
            }
        }
    }

    #[inline]
    pub fn scroll_config_paragraph(&mut self, offset: i64) {
        let new_offset = (self.config_paragraph_offset as i64 + offset).max(0);
        self.config_paragraph_offset = new_offset.min(u16::MAX as i64) as u16;
    }

    #[inline]
    pub fn toggle_config_display_mode(&mut self) {
        self.config_display_mode = match self.config_display_mode {
            ConfigDisplayMode::Global => ConfigDisplayMode::Selected,
            ConfigDisplayMode::Selected => ConfigDisplayMode::Global,
        };
        self.reset_config_scroll();
    }

    #[inline]
    pub fn jump_to_first_item(&mut self) {
        let items_len = self.items_len();
        if items_len > 0 {
            self.host_state.select(Some(0));
            self.hosts_offset = 0;
            self.reset_config_scroll();
        }
    }

    #[inline]
    pub fn jump_to_last_item(&mut self) {
        let items_len = self.items_len();
        if items_len > 0 {
            self.host_state.select(Some(items_len - 1));
            self.reset_config_scroll();
        }
    }

    #[inline]
    pub fn scroll_half_page(&mut self, down: bool) {
        let items_len = self.items_len();

        if items_len == 0 {
            return;
        }

        // Half of the rows visible at the last draw; before the first draw,
        // fall back to DEFAULT_HALF_PAGE_SIZE.
        let half_page = if self.hosts_visible_rows > 0 {
            (self.hosts_visible_rows / 2).max(1)
        } else {
            DEFAULT_HALF_PAGE_SIZE
        }
        .min(items_len);

        let current = self.host_state.selected().unwrap_or(0);
        let new_pos = if down {
            (current + half_page).min(items_len - 1)
        } else {
            current.saturating_sub(half_page)
        };

        self.host_state.select(Some(new_pos));
        self.reset_config_scroll();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn item(name: &str) -> SshGroupItem {
        SshGroupItem {
            name: name.to_string(),
            full_name: name.to_string(),
            connection_count: 0,
            last_used: 0,
            host_config: Default::default(),
            comment: None,
        }
    }

    pub(crate) fn test_app(groups: Vec<SshGroup>) -> App {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join("fast_ssh_tests");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!(
            "app_db_{}_{}.ron",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let db = FileDatabase::new(&path).unwrap();
        let _ = fs::remove_file(&path);
        App::from_parts(db, SshConfigStore { groups })
    }

    pub(crate) fn groups() -> Vec<SshGroup> {
        vec![
            SshGroup {
                name: "Dev".to_string(),
                items: vec![item("dev-a"), item("dev-b")],
            },
            SshGroup {
                name: "Prod".to_string(),
                items: vec![item("db"), item("web")],
            },
        ]
    }

    #[test]
    fn test_exit_search_selects_result_in_its_group() {
        let mut app = test_app(groups());
        app.host_state.select(Some(1));

        app.enter_search_mode();
        for c in "web".chars() {
            app.search_add_char(c);
        }
        app.exit_search_mode();

        assert_eq!(app.selected_group, 1);
        assert_eq!(app.host_state.selected(), Some(1));
        assert_eq!(app.get_selected_item().unwrap().name, "web");
    }

    #[test]
    fn test_exit_search_without_result_restores_selection() {
        let mut app = test_app(groups());
        app.selected_group = 1;
        app.host_state.select(Some(1));

        app.enter_search_mode();
        for c in "zzz".chars() {
            app.search_add_char(c);
        }
        assert_eq!(app.search_result_count(), 0);
        app.exit_search_mode();

        assert_eq!(app.selected_group, 1);
        assert_eq!(app.get_selected_item().unwrap().name, "web");
    }

    #[test]
    fn test_get_items_range_clamps_in_search_mode() {
        let mut app = test_app(groups());
        app.enter_search_mode();
        assert_eq!(app.get_items_range(0, 100).len(), 4);
        assert_eq!(app.get_items_range(2, 100).len(), 2);
        assert!(app.get_items_range(10, 20).is_empty());
    }
}
