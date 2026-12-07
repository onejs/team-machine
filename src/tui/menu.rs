//! centered inverted keyboard menu used by `tm run` and friends.

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{
    cursor, execute, queue,
    style::{Attribute, Print, SetAttribute},
    terminal::{self, Clear, ClearType},
};
use std::io::{self, Write, stdout};
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum MenuItem {
    Action { id: String, label: String },
    Disabled { label: String },
    Separator,
}

#[derive(Debug, Clone)]
pub struct Menu {
    pub title: Option<String>,
    pub hint: Option<String>,
    pub items: Vec<MenuItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuOutcome {
    Chosen(String),
    Cancel,
}

pub fn run_menu(menu: &Menu) -> Result<MenuOutcome> {
    run_menu_until(menu, None)
}

pub fn run_menu_until(menu: &Menu, refresh: Option<Duration>) -> Result<MenuOutcome> {
    if selectable_ids(&menu.items).is_empty() {
        anyhow::bail!("menu has no selectable items");
    }

    let mut stdout = stdout();
    enable_raw_mode().context("enable raw mode")?;
    execute!(stdout, EnterAlternateScreen, cursor::Hide).context("enter alternate screen")?;
    let result = run_menu_loop(&mut stdout, menu, refresh);
    disable_raw_mode().ok();
    execute!(io::stdout(), cursor::Show, LeaveAlternateScreen).ok();
    result
}

fn run_menu_loop(
    terminal: &mut io::Stdout,
    menu: &Menu,
    refresh: Option<Duration>,
) -> Result<MenuOutcome> {
    let ids = selectable_ids(&menu.items);
    let mut cursor = 0usize;
    let mut redraw = true;
    loop {
        if redraw {
            draw_menu(terminal, menu, cursor)?;
            redraw = false;
        }
        let timeout = refresh.unwrap_or(Duration::from_millis(250));
        if !event::poll(timeout)? {
            continue;
        }
        redraw = true;
        match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    cursor = cursor.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if cursor + 1 < ids.len() {
                        cursor += 1;
                    }
                }
                KeyCode::PageUp => {
                    cursor = cursor.saturating_sub(page_size(menu));
                }
                KeyCode::PageDown => {
                    cursor = (cursor + page_size(menu)).min(ids.len().saturating_sub(1));
                }
                KeyCode::Home => cursor = 0,
                KeyCode::End => cursor = ids.len().saturating_sub(1),
                KeyCode::Enter => return Ok(MenuOutcome::Chosen(ids[cursor].clone())),
                KeyCode::Esc | KeyCode::Char('q') => return Ok(MenuOutcome::Cancel),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(MenuOutcome::Cancel);
                }
                KeyCode::Char(digit) if digit.is_ascii_digit() && ids.len() <= 9 => {
                    let n = digit.to_digit(10).unwrap_or(0) as usize;
                    if (1..=ids.len()).contains(&n) {
                        cursor = n - 1;
                    }
                }
                _ => {}
            },
            Event::Resize(_, _) => {}
            _ => {}
        }
    }
}

fn page_size(menu: &Menu) -> usize {
    let height = terminal::size().map(|(_, height)| height).unwrap_or(24) as usize;
    body_height(menu, height).max(1)
}

fn selectable_ids(items: &[MenuItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| match item {
            MenuItem::Action { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn chrome_lines(menu: &Menu) -> usize {
    let mut n = 0;
    if menu.title.is_some() {
        n += 2;
    }
    if menu.hint.is_some() {
        n += 2;
    }
    n
}

fn body_height(menu: &Menu, area_height: usize) -> usize {
    area_height.saturating_sub(chrome_lines(menu)).max(1)
}

/// Slice of `items` that should be drawn so `cursor` (selectable index) stays
/// in view when the body is taller than `body_height`.
pub(crate) fn visible_item_window(
    items: &[MenuItem],
    cursor: usize,
    body_height: usize,
) -> (usize, usize) {
    if items.is_empty() || body_height == 0 {
        return (0, 0);
    }
    if items.len() <= body_height {
        return (0, items.len());
    }
    let selected = selected_item_index(items, cursor);
    let mut start = selected.saturating_sub(body_height / 2);
    let mut end = start.saturating_add(body_height);
    if end > items.len() {
        end = items.len();
        start = end.saturating_sub(body_height);
    }
    (start, end)
}

fn selected_item_index(items: &[MenuItem], cursor: usize) -> usize {
    let mut selectable = 0usize;
    for (index, item) in items.iter().enumerate() {
        if matches!(item, MenuItem::Action { .. }) {
            if selectable == cursor {
                return index;
            }
            selectable += 1;
        }
    }
    0
}

fn draw_menu(out: &mut io::Stdout, menu: &Menu, cursor: usize) -> Result<()> {
    let (width, height) = terminal::size()?;
    let mut lines: Vec<(String, Attribute)> = Vec::new();
    if let Some(title) = &menu.title {
        let count = selectable_ids(&menu.items).len();
        let heading = if count > 1 {
            format!("{title}  {}/{}", cursor + 1, count)
        } else {
            title.clone()
        };
        lines.push((heading, Attribute::Dim));
        lines.push((String::new(), Attribute::Reset));
    }
    let (start, end) = visible_item_window(&menu.items, cursor, body_height(menu, height as usize));
    let selected_index = selected_item_index(&menu.items, cursor);
    for (index, item) in menu.items.iter().enumerate().take(end).skip(start) {
        let (label, style) = match item {
            MenuItem::Action { label, .. } => (
                truncate_label(label, width as usize),
                if index == selected_index {
                    Attribute::Reverse
                } else {
                    Attribute::Reset
                },
            ),
            MenuItem::Disabled { label } => (truncate_label(label, width as usize), Attribute::Dim),
            MenuItem::Separator => (" ──────── ".to_string(), Attribute::Dim),
        };
        lines.push((label, style));
    }
    if let Some(hint) = &menu.hint {
        lines.push((String::new(), Attribute::Reset));
        lines.push((hint.clone(), Attribute::Dim));
    }
    let line_width = lines
        .iter()
        .map(|(line, _)| unicode_width::UnicodeWidthStr::width(line.as_str()))
        .max()
        .unwrap_or(8)
        .max(8)
        .min(width as usize);
    let x = width.saturating_sub(line_width as u16) / 2;
    let y = height.saturating_sub(lines.len().min(height as usize) as u16) / 2;
    queue!(out, SetAttribute(Attribute::Reset), Clear(ClearType::All))?;
    for (index, (line, style)) in lines.iter().take(height as usize).enumerate() {
        let text: String = line.chars().filter(|c| !c.is_control()).collect();
        queue!(
            out,
            cursor::MoveTo(x, y + index as u16),
            SetAttribute(*style),
            Print(truncate(&text, width.saturating_sub(x) as usize)),
            SetAttribute(Attribute::Reset)
        )?;
    }
    out.flush()?;
    Ok(())
}

fn truncate_label(label: &str, width: usize) -> String {
    truncate(&format!(" {label} "), width)
}

fn truncate(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}
