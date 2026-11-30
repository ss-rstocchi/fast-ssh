use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::app::{App, AppState};

/// Waits for the next terminal event and applies it. Returns whether the
/// screen needs to be redrawn.
pub fn handle_inputs(app: &mut App) -> Result<bool> {
    let redraw = match event::read()? {
        // On Windows crossterm reports key releases as well; processing them
        // would apply every keystroke twice.
        Event::Key(key) if key.kind == KeyEventKind::Release => false,
        // Raw mode swallows SIGINT, so Ctrl+C must be handled here or it's
        // dead in search mode and toggles the config pane / spawns sftp in
        // normal mode (including Ctrl+Shift+C or Caps Lock).
        Event::Key(key)
            if matches!(key.code, KeyCode::Char('c' | 'C'))
                && key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            app.should_quit = true;
            false
        }
        Event::Key(key) => match app.state {
            AppState::Normal => handle_input_normal_mode(app, key.code, key.modifiers),
            AppState::Searching if app.search_browsing => {
                handle_input_search_results(app, key.code, key.modifiers)
            }
            AppState::Searching => handle_input_search_mode(app, key.code, key.modifiers),
        },
        Event::Resize(_, _) => true,
        // Mouse, focus and paste events change nothing
        _ => false,
    };
    Ok(redraw)
}

#[inline]
fn no_ctrl_or_alt(modifiers: KeyModifiers) -> bool {
    !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// Handle input in normal mode. Returns whether the event changed app state.
fn handle_input_normal_mode(app: &mut App, key: KeyCode, modifiers: KeyModifiers) -> bool {
    let is_plain_g = key == KeyCode::Char('g') && no_ctrl_or_alt(modifiers);
    // Any key other than plain `g` cancels a pending `gg`
    let cleared_g = if !is_plain_g && app.pending_g {
        app.pending_g = false;
        true
    } else {
        false
    };

    // Handle mode-specific commands first
    if no_ctrl_or_alt(modifiers) {
        match key {
            KeyCode::Char('c') => {
                app.toggle_config_display_mode();
                return true;
            }
            KeyCode::Char('?') => {
                app.show_help = !app.show_help;
                return true;
            }
            KeyCode::Char('s') | KeyCode::Char('/') => {
                app.enter_search_mode();
                return true;
            }
            KeyCode::Char('q') => {
                app.should_quit = true;
                return true;
            }
            KeyCode::Char('K') => {
                if app.get_selected_item().is_some() {
                    app.should_copy_ssh_key = true;
                    app.should_quit = true;
                    return true;
                }
                return cleared_g;
            }
            KeyCode::Char('C') => {
                if app.get_selected_item().is_some() {
                    app.should_copy_files = true;
                    app.should_quit = true;
                    return true;
                }
                return cleared_g;
            }
            _ => {}
        }
    }

    // Handle navigation
    handle_normal_mode_navigation(app, key, modifiers) || cleared_g
}

/// Handle navigation in normal mode. Returns whether the event was handled.
#[inline]
fn handle_normal_mode_navigation(app: &mut App, key: KeyCode, modifiers: KeyModifiers) -> bool {
    let plain = no_ctrl_or_alt(modifiers);
    match key {
        // Group navigation
        KeyCode::Tab if plain => app.change_selected_group(true),
        KeyCode::BackTab if plain => app.change_selected_group(false),
        KeyCode::Left if plain => app.change_selected_group(false),
        KeyCode::Char('h') if plain => app.change_selected_group(false),
        KeyCode::Right if plain => app.change_selected_group(true),
        KeyCode::Char('l') if plain => app.change_selected_group(true),
        KeyCode::Char(' ') if plain => app.select_recents_group(),

        // Item navigation
        KeyCode::Down if plain => app.change_selected_item(true),
        KeyCode::Char('j') if plain => app.change_selected_item(true),
        KeyCode::Up if plain => app.change_selected_item(false),
        KeyCode::Char('k') if plain => app.change_selected_item(false),

        // Config scrolling
        KeyCode::PageDown if plain => app.scroll_config_paragraph(1),
        KeyCode::PageUp if plain => app.scroll_config_paragraph(-1),

        // Enter to connect
        KeyCode::Enter if plain => {
            if app.get_selected_item().is_some() {
                app.should_spawn_ssh = true;
            } else {
                return false;
            }
        }

        _ => {
            // Handle common vim-like navigation
            return handle_vim_navigation(app, key, modifiers);
        }
    }
    true
}

/// Handle input in search mode: typing filters live, arrows move the
/// selection, Enter connects to the highlighted (top-ranked) result and Esc
/// moves focus to the results for vim navigation.
fn handle_input_search_mode(app: &mut App, key: KeyCode, modifiers: KeyModifiers) -> bool {
    match key {
        KeyCode::Esc => app.search_browsing = true,
        KeyCode::Enter => {
            if app.get_selected_item().is_some() {
                app.should_spawn_ssh = true;
            } else {
                return false;
            }
        }
        KeyCode::Down => app.change_selected_item(true),
        KeyCode::Up => app.change_selected_item(false),
        KeyCode::PageDown => app.scroll_config_paragraph(1),
        KeyCode::PageUp => app.scroll_config_paragraph(-1),
        KeyCode::Char('j' | 'n') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.change_selected_item(true)
        }
        KeyCode::Char('k' | 'p') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.change_selected_item(false)
        }
        KeyCode::Char('w') if modifiers.contains(KeyModifiers::CONTROL) => app.search_del_word(),
        KeyCode::Backspace if modifiers.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) => {
            app.search_del_word()
        }
        KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => app.search_clear(),
        KeyCode::Char(c) if no_ctrl_or_alt(modifiers) => app.search_add_char(c),
        KeyCode::Backspace => app.search_del_char(),
        _ => return false,
    }
    true
}

/// Handle input on the search results, after Esc left the query: vim keys
/// move the selection, `i`, `a` or `/` edit the query again and Esc leaves
/// search with the selected host selected in its group.
fn handle_input_search_results(app: &mut App, key: KeyCode, modifiers: KeyModifiers) -> bool {
    let plain = no_ctrl_or_alt(modifiers);
    let is_plain_g = key == KeyCode::Char('g') && plain;
    let cleared_g = if !is_plain_g && app.pending_g {
        app.pending_g = false;
        true
    } else {
        false
    };

    match key {
        KeyCode::Esc => app.exit_search_mode(),
        KeyCode::Char('i' | 'a' | '/') if modifiers.is_empty() => app.search_browsing = false,
        KeyCode::Char('q') if plain => app.should_quit = true,
        KeyCode::Enter if plain => {
            if app.get_selected_item().is_some() {
                app.should_spawn_ssh = true;
            } else {
                return cleared_g;
            }
        }
        KeyCode::Down if plain => app.change_selected_item(true),
        KeyCode::Char('j') if plain || modifiers.contains(KeyModifiers::CONTROL) => {
            app.change_selected_item(true)
        }
        KeyCode::Up if plain => app.change_selected_item(false),
        KeyCode::Char('k') if plain || modifiers.contains(KeyModifiers::CONTROL) => {
            app.change_selected_item(false)
        }
        KeyCode::Char('n') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.change_selected_item(true)
        }
        KeyCode::Char('p') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.change_selected_item(false)
        }
        KeyCode::PageDown if plain => app.scroll_config_paragraph(1),
        KeyCode::PageUp if plain => app.scroll_config_paragraph(-1),
        _ => return handle_vim_navigation(app, key, modifiers) || cleared_g,
    }
    true
}

/// Handle vim-like navigation common to both modes.
#[inline]
fn handle_vim_navigation(app: &mut App, key: KeyCode, modifiers: KeyModifiers) -> bool {
    let plain = no_ctrl_or_alt(modifiers);
    match key {
        // gg to go to top
        KeyCode::Char('g') if plain => {
            if app.pending_g {
                app.jump_to_first_item();
                app.pending_g = false;
            } else {
                app.pending_g = true;
            }
        }
        // G to go to bottom
        KeyCode::Char('G') if plain => app.jump_to_last_item(),
        // Ctrl+d for half-page down
        KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.scroll_half_page(true);
        }
        // Ctrl+u for half-page up
        KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.scroll_half_page(false);
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{groups, test_app};

    fn press(app: &mut App, keys: &str) {
        for c in keys.chars() {
            let key = KeyCode::Char(c);
            match app.state {
                AppState::Normal => handle_input_normal_mode(app, key, KeyModifiers::NONE),
                AppState::Searching if app.search_browsing => {
                    handle_input_search_results(app, key, KeyModifiers::NONE)
                }
                AppState::Searching => handle_input_search_mode(app, key, KeyModifiers::NONE),
            };
        }
    }

    fn esc(app: &mut App) {
        match app.search_browsing {
            true => handle_input_search_results(app, KeyCode::Esc, KeyModifiers::NONE),
            false => handle_input_search_mode(app, KeyCode::Esc, KeyModifiers::NONE),
        };
    }

    #[test]
    fn test_search_vim_keys_after_esc() {
        let mut app = test_app(groups());
        press(&mut app, "/");
        // j and k are typed into the query
        press(&mut app, "jk");
        assert_eq!(app.searcher.search_string(), "jk");
        handle_input_search_mode(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);

        // Esc focuses the results: j/k/G/gg navigate, the query is unchanged
        press(&mut app, "d");
        esc(&mut app);
        assert!(app.search_browsing);
        assert_eq!(app.search_result_count(), 4);
        press(&mut app, "jj");
        assert_eq!(app.host_state.selected(), Some(2));
        press(&mut app, "k");
        assert_eq!(app.host_state.selected(), Some(1));
        press(&mut app, "G");
        assert_eq!(app.host_state.selected(), Some(3));
        press(&mut app, "gg");
        assert_eq!(app.host_state.selected(), Some(0));
        assert_eq!(app.searcher.search_string(), "d");

        // i goes back to typing
        press(&mut app, "ib");
        assert!(!app.search_browsing);
        assert_eq!(app.searcher.search_string(), "db");

        // A second Esc leaves search with the host selected in its group
        esc(&mut app);
        esc(&mut app);
        assert!(matches!(app.state, AppState::Normal));
        assert!(!app.search_browsing);
        assert_eq!(app.get_selected_item().unwrap().name, "db");
    }

    #[test]
    fn test_entering_search_starts_typing() {
        let mut app = test_app(groups());
        press(&mut app, "/");
        esc(&mut app);
        press(&mut app, "q");
        assert!(app.should_quit);

        let mut app = test_app(groups());
        press(&mut app, "/");
        esc(&mut app);
        esc(&mut app);
        press(&mut app, "/");
        assert!(!app.search_browsing);
    }

    #[test]
    fn test_modifiers_and_unbound_keys_do_not_trigger_normal_actions() {
        let mut app = test_app(groups());
        app.host_state.select(Some(0));

        assert!(!handle_input_normal_mode(
            &mut app,
            KeyCode::Char('q'),
            KeyModifiers::CONTROL
        ));
        assert!(!app.should_quit);

        assert!(!handle_input_normal_mode(
            &mut app,
            KeyCode::Char('C'),
            KeyModifiers::CONTROL
        ));
        assert!(!app.should_copy_files);

        assert!(!handle_input_normal_mode(
            &mut app,
            KeyCode::Char('g'),
            KeyModifiers::CONTROL
        ));
        assert!(!app.pending_g);

        assert!(!handle_input_normal_mode(
            &mut app,
            KeyCode::Char('z'),
            KeyModifiers::NONE
        ));
    }

    #[test]
    fn test_search_mode_allows_config_scrolling() {
        let mut app = test_app(groups());
        press(&mut app, "/");

        assert!(handle_input_search_mode(
            &mut app,
            KeyCode::PageDown,
            KeyModifiers::NONE
        ));
        assert_eq!(app.config_paragraph_offset, 1);

        esc(&mut app);
        assert!(handle_input_search_results(
            &mut app,
            KeyCode::PageDown,
            KeyModifiers::NONE
        ));
        assert_eq!(app.config_paragraph_offset, 2);
        assert!(handle_input_search_results(
            &mut app,
            KeyCode::PageUp,
            KeyModifiers::NONE
        ));
        assert_eq!(app.config_paragraph_offset, 1);
    }
}
