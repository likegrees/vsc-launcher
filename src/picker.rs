//! The state behind the interactive list.
//!
//! Deliberately free of any terminal I/O: every key press is a pure state
//! transition, so the navigation and filtering rules can be tested directly.
//! `ui` owns the drawing and the event loop.

use crate::model::Runnable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Cancel,
    Backspace,
    Char(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing changed; no need to redraw.
    Ignored,
    Redraw,
    /// The user chose the entry at this index in the original list.
    Accept(usize),
    Cancel,
}

pub struct Picker {
    items: Vec<Runnable>,
    haystacks: Vec<String>,
    filter: String,
    /// Indices into `items` that match the current filter.
    visible: Vec<usize>,
    /// Position within `visible`.
    cursor: usize,
    /// First visible row, for lists taller than the window.
    offset: usize,
}

impl Picker {
    pub fn new(items: Vec<Runnable>) -> Self {
        let haystacks = items.iter().map(Runnable::haystack).collect();
        let visible = (0..items.len()).collect();
        Self {
            items,
            haystacks,
            filter: String::new(),
            visible,
            cursor: 0,
            offset: 0,
        }
    }

    pub fn items(&self) -> &[Runnable] {
        &self.items
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Indices into `items`, in display order.
    pub fn visible(&self) -> &[usize] {
        &self.visible
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    /// The entry under the cursor, as an index into `items`.
    pub fn selected(&self) -> Option<usize> {
        self.visible.get(self.cursor).copied()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// Every whitespace-separated term must appear somewhere in the entry, so
    /// `vscl` + `int test` narrows to "run integration tests".
    fn matches(&self, index: usize) -> bool {
        let haystack = &self.haystacks[index];
        self.filter
            .split_whitespace()
            .all(|term| haystack.contains(&term.to_lowercase()))
    }

    fn refilter(&mut self) {
        // Keep the highlighted entry highlighted where possible.
        let previous = self.selected();
        self.visible = (0..self.items.len()).filter(|i| self.matches(*i)).collect();
        self.cursor = previous
            .and_then(|item| self.visible.iter().position(|v| *v == item))
            .unwrap_or(0);
        self.offset = 0;
    }

    /// Scroll so the cursor is inside a window `height` rows tall.
    pub fn scroll_into_view(&mut self, height: usize) {
        if height == 0 {
            self.offset = 0;
            return;
        }
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        let max_offset = self.visible.len().saturating_sub(height);
        self.offset = self.offset.min(max_offset);
    }

    /// Move the cursor by `delta`, wrapping at both ends.
    fn move_by(&mut self, delta: isize) -> Action {
        if self.visible.is_empty() {
            return Action::Ignored;
        }
        let len = self.visible.len() as isize;
        self.cursor = (((self.cursor as isize + delta) % len + len) % len) as usize;
        Action::Redraw
    }

    pub fn on_key(&mut self, key: Key) -> Action {
        match key {
            Key::Up => self.move_by(-1),
            Key::Down => self.move_by(1),
            Key::PageUp => self.move_by(-5),
            Key::PageDown => self.move_by(5),
            Key::Home => {
                if self.visible.is_empty() || self.cursor == 0 {
                    return Action::Ignored;
                }
                self.cursor = 0;
                Action::Redraw
            }
            Key::End => {
                if self.visible.is_empty() || self.cursor + 1 == self.visible.len() {
                    return Action::Ignored;
                }
                self.cursor = self.visible.len() - 1;
                Action::Redraw
            }
            Key::Enter => match self.selected() {
                Some(index) => Action::Accept(index),
                None => Action::Ignored,
            },
            Key::Cancel => Action::Cancel,
            Key::Backspace => {
                if self.filter.pop().is_none() {
                    return Action::Ignored;
                }
                self.refilter();
                Action::Redraw
            }
            Key::Char(c) => {
                self.filter.push(c);
                self.refilter();
                Action::Redraw
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    fn item(name: &str, detail: &str) -> Runnable {
        Runnable {
            name: name.to_string(),
            kind: Kind::Task,
            detail: detail.to_string(),
            group: None,
        }
    }

    fn picker() -> Picker {
        Picker::new(vec![
            item("build", "cargo build"),
            item("test", "cargo test"),
            item("run integration tests", "./it.sh"),
        ])
    }

    fn names(picker: &Picker) -> Vec<&str> {
        picker
            .visible()
            .iter()
            .map(|i| picker.items()[*i].name.as_str())
            .collect()
    }

    fn type_text(picker: &mut Picker, text: &str) {
        for c in text.chars() {
            picker.on_key(Key::Char(c));
        }
    }

    #[test]
    fn starts_on_the_first_entry_with_everything_visible() {
        let picker = picker();
        assert_eq!(picker.cursor(), 0);
        assert_eq!(picker.visible().len(), 3);
        assert_eq!(picker.selected(), Some(0));
    }

    #[test]
    fn moves_down_and_up() {
        let mut picker = picker();
        assert_eq!(picker.on_key(Key::Down), Action::Redraw);
        assert_eq!(picker.selected(), Some(1));
        picker.on_key(Key::Up);
        assert_eq!(picker.selected(), Some(0));
    }

    #[test]
    fn wraps_around_at_both_ends() {
        let mut picker = picker();
        picker.on_key(Key::Up);
        assert_eq!(
            picker.selected(),
            Some(2),
            "up from the top wraps to the end"
        );
        picker.on_key(Key::Down);
        assert_eq!(
            picker.selected(),
            Some(0),
            "down from the end wraps to the top"
        );
    }

    #[test]
    fn jumps_to_the_first_and_last_entry() {
        let mut picker = picker();
        picker.on_key(Key::End);
        assert_eq!(picker.selected(), Some(2));
        picker.on_key(Key::Home);
        assert_eq!(picker.selected(), Some(0));
    }

    #[test]
    fn ignores_home_and_end_when_already_there() {
        let mut picker = picker();
        assert_eq!(picker.on_key(Key::Home), Action::Ignored);
        picker.on_key(Key::End);
        assert_eq!(picker.on_key(Key::End), Action::Ignored);
    }

    #[test]
    fn pages_move_several_entries_at_once() {
        let mut picker = picker();
        picker.on_key(Key::PageDown);
        // Only three entries, so paging wraps around to the third.
        assert_eq!(picker.selected(), Some(2));
    }

    #[test]
    fn enter_accepts_the_highlighted_entry() {
        let mut picker = picker();
        picker.on_key(Key::Down);
        assert_eq!(picker.on_key(Key::Enter), Action::Accept(1));
    }

    #[test]
    fn escape_cancels() {
        assert_eq!(picker().on_key(Key::Cancel), Action::Cancel);
    }

    #[test]
    fn typing_filters_the_list() {
        let mut picker = picker();
        type_text(&mut picker, "test");
        assert_eq!(names(&picker), vec!["test", "run integration tests"]);
        assert_eq!(picker.filter(), "test");
    }

    #[test]
    fn filtering_is_case_insensitive() {
        let mut picker = picker();
        type_text(&mut picker, "BUILD");
        assert_eq!(names(&picker), vec!["build"]);
    }

    #[test]
    fn filtering_also_searches_the_detail_line() {
        let mut picker = picker();
        type_text(&mut picker, "it.sh");
        assert_eq!(names(&picker), vec!["run integration tests"]);
    }

    #[test]
    fn every_search_term_must_match() {
        let mut picker = picker();
        type_text(&mut picker, "int test");
        assert_eq!(names(&picker), vec!["run integration tests"]);
    }

    #[test]
    fn backspace_widens_the_filter_again() {
        let mut picker = picker();
        type_text(&mut picker, "buildx");
        assert!(picker.is_empty());
        picker.on_key(Key::Backspace);
        assert_eq!(names(&picker), vec!["build"]);
    }

    #[test]
    fn backspace_on_an_empty_filter_does_nothing() {
        let mut picker = picker();
        assert_eq!(picker.on_key(Key::Backspace), Action::Ignored);
    }

    #[test]
    fn filtering_keeps_the_highlighted_entry_when_it_survives() {
        let mut picker = picker();
        picker.on_key(Key::End);
        assert_eq!(picker.selected(), Some(2));
        type_text(&mut picker, "test");
        assert_eq!(picker.selected(), Some(2), "cursor follows the same entry");
    }

    #[test]
    fn filtering_falls_back_to_the_first_entry() {
        let mut picker = picker();
        picker.on_key(Key::End);
        type_text(&mut picker, "build");
        assert_eq!(picker.selected(), Some(0));
    }

    #[test]
    fn enter_does_nothing_when_nothing_matches() {
        let mut picker = picker();
        type_text(&mut picker, "zzz");
        assert!(picker.is_empty());
        assert_eq!(picker.on_key(Key::Enter), Action::Ignored);
        assert_eq!(picker.on_key(Key::Down), Action::Ignored);
    }

    #[test]
    fn handles_an_empty_list() {
        let mut picker = Picker::new(Vec::new());
        assert_eq!(picker.selected(), None);
        assert_eq!(picker.on_key(Key::Enter), Action::Ignored);
        assert_eq!(picker.on_key(Key::Down), Action::Ignored);
        assert_eq!(picker.on_key(Key::Cancel), Action::Cancel);
    }

    #[test]
    fn scrolls_to_keep_the_cursor_in_a_short_window() {
        let items: Vec<_> = (0..10).map(|i| item(&format!("t{i}"), "")).collect();
        let mut picker = Picker::new(items);

        picker.scroll_into_view(3);
        assert_eq!(picker.offset(), 0);

        for _ in 0..4 {
            picker.on_key(Key::Down);
        }
        picker.scroll_into_view(3);
        assert_eq!(picker.offset(), 2, "cursor 4 is the last of rows 2..=4");

        picker.on_key(Key::Home);
        picker.scroll_into_view(3);
        assert_eq!(picker.offset(), 0);
    }

    #[test]
    fn never_scrolls_past_the_end_of_the_list() {
        let items: Vec<_> = (0..4).map(|i| item(&format!("t{i}"), "")).collect();
        let mut picker = Picker::new(items);
        picker.on_key(Key::End);
        picker.scroll_into_view(10);
        assert_eq!(picker.offset(), 0);
    }
}
