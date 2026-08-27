//! Terminal rendering for the interactive picker.
//!
//! All drawing goes to stderr so that piping stdout stays useful, and the list
//! is erased before the chosen command runs, leaving a clean scrollback.

use std::io::{IsTerminal, Write};

use anyhow::{bail, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, queue, style, terminal};

use crate::model::{Kind, Runnable};
use crate::picker::{Action, Key, Picker};

/// Most rows the list will ever occupy.
const MAX_ROWS: usize = 15;

fn colours_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal()
}

/// Translate a terminal key event into a picker key.
///
/// Returns `None` for keys the picker does not care about.
fn translate(event: KeyEvent) -> Option<Key> {
    let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
    Some(match event.code {
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Cancel,
        KeyCode::Backspace => Key::Backspace,
        // Readline habits: ^N / ^P move, ^C and ^D leave.
        KeyCode::Char('n') if ctrl => Key::Down,
        KeyCode::Char('p') if ctrl => Key::Up,
        KeyCode::Char('c' | 'd') if ctrl => Key::Cancel,
        KeyCode::Char(c) if !ctrl => Key::Char(c),
        _ => return None,
    })
}

fn tag_colour(kind: Kind) -> style::Color {
    match kind {
        Kind::Launch => style::Color::Green,
        Kind::Compound => style::Color::Magenta,
        Kind::Task => style::Color::Blue,
    }
}

struct Screen {
    /// Rows drawn by the previous frame, so they can be erased.
    height: u16,
    colour: bool,
}

impl Screen {
    fn new() -> Self {
        Self {
            height: 0,
            colour: colours_enabled(),
        }
    }

    fn dim(&self, text: &str) -> String {
        if self.colour {
            format!("\x1b[2m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn coloured(&self, text: &str, colour: style::Color) -> String {
        if !self.colour {
            return text.to_string();
        }
        let code = match colour {
            style::Color::Green => 32,
            style::Color::Magenta => 35,
            style::Color::Blue => 34,
            style::Color::Cyan => 36,
            _ => 39,
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }

    fn erase(&mut self, out: &mut impl Write) -> Result<()> {
        if self.height > 0 {
            queue!(
                out,
                cursor::MoveToPreviousLine(self.height),
                terminal::Clear(terminal::ClearType::FromCursorDown)
            )?;
            self.height = 0;
        }
        Ok(())
    }

    fn draw(&mut self, out: &mut impl Write, picker: &mut Picker, rows: usize) -> Result<()> {
        self.erase(out)?;

        let mut lines: Vec<String> = Vec::new();
        let total = picker.visible().len();

        let hint = self.dim("↑↓ move · type to filter · ⏎ run · esc cancel");
        let counter = self.dim(&format!(
            "{}/{}",
            total.min(1) * (picker.cursor() + 1),
            total
        ));
        lines.push(format!("{hint}   {counter}"));

        let prompt = self.coloured("❯", style::Color::Cyan);
        let caret = if self.colour { "\x1b[7m \x1b[0m" } else { "_" };
        lines.push(format!("{prompt} {}{caret}", picker.filter()));

        picker.scroll_into_view(rows);
        let start = picker.offset();
        let end = (start + rows).min(total);

        if total == 0 {
            lines.push(self.dim("  nothing matches"));
        }

        // Width of the name column, sized to what is on screen.
        let name_width = picker.visible()[start..end]
            .iter()
            .map(|i| picker.items()[*i].name.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(8, 34);

        for row in start..end {
            let item = &picker.items()[picker.visible()[row]];
            let selected = row == picker.cursor();

            let name = pad(&item.name, name_width);
            let tag = pad(item.kind.tag(), 8);
            let mut line = if selected {
                let marker = self.coloured("▸", style::Color::Cyan);
                format!(
                    "{marker} {}",
                    if self.colour {
                        format!("\x1b[1m{name}\x1b[0m")
                    } else {
                        name
                    }
                )
            } else {
                format!("  {name}")
            };
            line.push_str(&format!(
                "  {}  {}",
                self.coloured(&tag, tag_colour(item.kind)),
                self.dim(&item.detail)
            ));
            lines.push(line.trim_end().to_string());
        }

        if end < total {
            lines.push(self.dim(&format!("  … {} more", total - end)));
        }

        for line in &lines {
            queue!(out, style::Print(line), style::Print("\r\n"))?;
        }
        self.height = lines.len() as u16;
        out.flush()?;
        Ok(())
    }
}

/// Pad to `width` display columns, truncating with an ellipsis when too long.
fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len > width {
        let kept: String = text.chars().take(width.saturating_sub(1)).collect();
        format!("{kept}…")
    } else {
        format!("{text}{}", " ".repeat(width - len))
    }
}

/// Show the list and return the entry the user chose, or `None` if they
/// cancelled.
pub fn choose(items: Vec<Runnable>) -> Result<Option<Runnable>> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("not running in a terminal — pass a name, or use --list");
    }

    let mut picker = Picker::new(items);
    let mut screen = Screen::new();
    let mut out = std::io::stderr();

    terminal::enable_raw_mode().context("switching the terminal to raw mode")?;
    execute!(out, cursor::Hide).ok();

    // Run the loop in a closure so the terminal is always restored, even on error.
    let outcome = (|| -> Result<Option<usize>> {
        loop {
            let rows = available_rows(&picker);
            screen.draw(&mut out, &mut picker, rows)?;

            let Event::Key(key) = event::read()? else {
                continue;
            };
            // Windows reports releases too; only act on presses.
            if key.kind != KeyEventKind::Press {
                continue;
            }
            let Some(key) = translate(key) else {
                continue;
            };
            match picker.on_key(key) {
                Action::Accept(index) => return Ok(Some(index)),
                Action::Cancel => return Ok(None),
                Action::Redraw | Action::Ignored => {}
            }
        }
    })();

    screen.erase(&mut out).ok();
    execute!(out, cursor::Show).ok();
    terminal::disable_raw_mode().ok();
    out.flush().ok();

    Ok(outcome?.map(|index| picker.items()[index].clone()))
}

fn available_rows(picker: &Picker) -> usize {
    // A terminal that reports no height at all (some pty setups) gets a sane default.
    let terminal_rows = terminal::size()
        .map(|(_, h)| h as usize)
        .ok()
        .filter(|h| *h > 0)
        .unwrap_or(24);
    // Leave room for the hint line, the filter line and the shell prompt.
    let budget = terminal_rows.saturating_sub(4).max(3);
    picker.visible().len().clamp(1, budget.min(MAX_ROWS))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn translates_the_navigation_keys() {
        assert_eq!(translate(press(KeyCode::Up)), Some(Key::Up));
        assert_eq!(translate(press(KeyCode::Down)), Some(Key::Down));
        assert_eq!(translate(press(KeyCode::Home)), Some(Key::Home));
        assert_eq!(translate(press(KeyCode::End)), Some(Key::End));
        assert_eq!(translate(press(KeyCode::PageUp)), Some(Key::PageUp));
        assert_eq!(translate(press(KeyCode::PageDown)), Some(Key::PageDown));
    }

    #[test]
    fn translates_accept_and_cancel() {
        assert_eq!(translate(press(KeyCode::Enter)), Some(Key::Enter));
        assert_eq!(translate(press(KeyCode::Esc)), Some(Key::Cancel));
        assert_eq!(translate(ctrl('c')), Some(Key::Cancel));
        assert_eq!(translate(ctrl('d')), Some(Key::Cancel));
    }

    #[test]
    fn translates_readline_style_movement() {
        assert_eq!(translate(ctrl('n')), Some(Key::Down));
        assert_eq!(translate(ctrl('p')), Some(Key::Up));
    }

    #[test]
    fn translates_typed_characters_for_the_filter() {
        assert_eq!(translate(press(KeyCode::Char('b'))), Some(Key::Char('b')));
        assert_eq!(translate(press(KeyCode::Char(' '))), Some(Key::Char(' ')));
        assert_eq!(translate(press(KeyCode::Backspace)), Some(Key::Backspace));
    }

    #[test]
    fn ignores_keys_the_picker_has_no_use_for() {
        assert_eq!(translate(press(KeyCode::F(1))), None);
        assert_eq!(translate(press(KeyCode::Insert)), None);
        // A control chord that is not bound must not leak into the filter.
        assert_eq!(translate(ctrl('z')), None);
    }

    #[test]
    fn pads_short_text_to_the_column_width() {
        assert_eq!(pad("ab", 5), "ab   ");
        assert_eq!(pad("abcde", 5), "abcde");
    }

    #[test]
    fn truncates_text_wider_than_the_column() {
        assert_eq!(pad("abcdefgh", 5), "abcd…");
        assert_eq!(pad("abcdefgh", 5).chars().count(), 5);
    }

    #[test]
    fn pads_multibyte_text_by_characters_not_bytes() {
        assert_eq!(pad("café", 6).chars().count(), 6);
    }
}
