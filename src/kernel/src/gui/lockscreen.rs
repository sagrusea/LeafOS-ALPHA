use super::compositor::{Rect, Surface};
use super::fonts::{FontId, draw_text_ttf, measure_text_ttf};
use super::renderer::{queue_pending_gui_frame};
use super::{backend as framebuffer, state};
use crate::sync::{Mutex, Once};
use crate::time::rtc;

const PASSWORD_CAPACITY: usize = 32;
const CARD_WIDTH: usize = 400;
const CARD_HEIGHT: usize = 190;
const CARD_BACKGROUND: (u8, u8, u8) = (24, 37, 53);
const CARD_BORDER: (u8, u8, u8) = (58, 79, 100);
const INPUT_BACKGROUND: (u8, u8, u8) = (13, 22, 34);
const BUTTON_BACKGROUND: (u8, u8, u8) = (43, 125, 112);
const TEXT: (u8, u8, u8) = (234, 243, 252);
const MUTED: (u8, u8, u8) = (148, 168, 188);
const ERROR: (u8, u8, u8) = (244, 126, 132);
const AVATAR_BACKGROUND: (u8, u8, u8) = (43, 125, 112);
const AVATAR_TEXT: (u8, u8, u8) = (234, 243, 252);
const CLOCK_FONT_SIZE: u16 = 52;
const GREETING_FONT_SIZE: u16 = 18;
const AVATAR_INITIAL_FONT_SIZE: u16 = 16;
const LABEL_FONT_SIZE: u16 = 14;
const BUTTON_FONT_SIZE: u16 = 15;
const MASKED_INPUT_FONT_SIZE: u16 = 16;
const FLOATING_GAP: usize = 12;
const FLOATING_BOTTOM_MARGIN: usize = 32;
const FLOATING_HORIZONTAL_PADDING: usize = 16;
const AVATAR_SIZE: usize = 48;
const AVATAR_RADIUS: usize = AVATAR_SIZE / 2;
const AVATAR_TOP: usize = 24;
const INPUT_TOP: usize = 88;
const INPUT_HEIGHT: usize = 36;
const INPUT_WIDTH: usize = 320;
const BUTTON_HEIGHT: usize = 32;
const BUTTON_WIDTH: usize = 160;
const BUTTON_TOP: usize = 142;
const ERROR_TOP: usize = 125;
const PIXEL_BYTES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Update {
    Ignored,
    Consumed,
    Redraw,
    FullRedraw,
}

#[derive(Clone, Copy)]
pub struct LockScreenState {
    pub is_locked: bool,
    pub password: [u8; PASSWORD_CAPACITY],
    pub password_len: usize,
    pub input: [u8; PASSWORD_CAPACITY],
    pub input_len: usize,
    pub setting_password: bool,
    pub error_message: [u8; PASSWORD_CAPACITY],
    pub error_len: usize,
    drawn_minute: Option<u64>,
    drawn_greeting: Option<u8>,
    drawn_input_len: Option<usize>,
    drawn_error_len: Option<usize>,
    drawn_setting_password: Option<bool>,
    drawn_password_mode: Option<bool>,
}

impl LockScreenState {
    pub const fn new() -> Self {
        Self {
            is_locked: false,
            password: [0; PASSWORD_CAPACITY],
            password_len: 0,
            input: [0; PASSWORD_CAPACITY],
            input_len: 0,
            setting_password: false,
            error_message: [0; PASSWORD_CAPACITY],
            error_len: 0,
            drawn_minute: None,
            drawn_greeting: None,
            drawn_input_len: None,
            drawn_error_len: None,
            drawn_setting_password: None,
            drawn_password_mode: None,
        }
    }

    fn is_visible(&self) -> bool {
        self.is_locked || self.setting_password
    }

    fn clear_input(&mut self) {
        self.input.fill(0);
        self.input_len = 0;
    }

    fn clear_error(&mut self) {
        self.error_message.fill(0);
        self.error_len = 0;
    }

    fn set_error(&mut self) {
        const MESSAGE: &[u8] = b"Incorrect password";
        self.error_message.fill(0);
        self.error_message[..MESSAGE.len()].copy_from_slice(MESSAGE);
        self.error_len = MESSAGE.len();
    }

    fn submit_password(&mut self) -> Update {
        if self.input[..self.input_len] == self.password[..self.password_len] {
            self.is_locked = false;
            self.clear_input();
            self.clear_error();
            Update::FullRedraw
        } else {
            self.clear_input();
            self.set_error();
            Update::Redraw
        }
    }

    fn save_password(&mut self) -> Update {
        self.password.fill(0);
        self.password[..self.input_len].copy_from_slice(&self.input[..self.input_len]);
        self.password_len = self.input_len;
        self.setting_password = false;
        self.clear_input();
        self.clear_error();
        Update::FullRedraw
    }

    fn handle_key(&mut self, byte: u8) -> Update {
        if !self.is_visible() {
            return Update::Ignored;
        }

        if byte == 27 && self.setting_password {
            self.setting_password = false;
            self.clear_input();
            self.clear_error();
            return Update::FullRedraw;
        }

        if byte == b'\n' || byte == b'\r' {
            if self.setting_password {
                return self.save_password();
            }
            if self.password_len == 0 {
                self.is_locked = false;
                self.clear_error();
                return Update::FullRedraw;
            }
            return self.submit_password();
        }

        if !self.setting_password && self.password_len == 0 && byte == b' ' {
            self.is_locked = false;
            return Update::FullRedraw;
        }

        if byte == 8 || byte == 127 {
            if self.input_len > 0 {
                self.input_len -= 1;
                self.input[self.input_len] = 0;
                self.clear_error();
                return Update::Redraw;
            }
            return Update::Consumed;
        }

        if (0x20..=0x7e).contains(&byte) {
            if self.input_len < PASSWORD_CAPACITY {
                self.input[self.input_len] = byte;
                self.input_len += 1;
                self.clear_error();
                return Update::Redraw;
            }
        }
        Update::Consumed
    }

    fn unlock_from_click(&mut self) -> Update {
        if !self.is_locked {
            return Update::Consumed;
        }
        if self.password_len == 0 {
            self.is_locked = false;
            self.clear_error();
            Update::FullRedraw
        } else {
            self.submit_password()
        }
    }
}

fn rtc_hour_minute() -> (u32, u32) {
    let (tv_sec, _) = crate::time::rtc::clock_realtime();
    let secs_today = tv_sec.rem_euclid(86_400) as u32;
    (secs_today / 3_600, (secs_today % 3_600) / 60)
}

impl Default for LockScreenState {
    fn default() -> Self {
        Self::new()
    }
}

static LOCK_SCREEN: Once<Mutex<LockScreenState>> = Once::new();

fn lock_state() -> &'static Mutex<LockScreenState> {
    LOCK_SCREEN.call_once(|| Mutex::new(LockScreenState::new()))
}

pub fn is_locked() -> bool {
    lock_state().lock().is_locked
}

pub(super) fn is_visible() -> bool {
    lock_state().lock().is_visible()
}

fn queue_update_at(old_cursor: (i32, i32), full_redraw: bool) {
    let mut gui = state().lock();
    queue_pending_gui_frame(&mut gui, old_cursor, full_redraw);
}

fn queue_update(full_redraw: bool) {
    let mut gui = state().lock();
    // Key input never moves the pointer: it is still drawn at `gui.cursor`
    // unless an unflushed mouse frame holds an older position, which
    // `queue_pending_gui_frame` preserves via `get_or_insert`.
    let cursor = gui.cursor;
    queue_pending_gui_frame(&mut gui, cursor, full_redraw);
}

pub fn lock_screen() {
    let changed = {
        let mut lock = lock_state().lock();
        if lock.is_locked {
            false
        } else {
            lock.is_locked = true;
            lock.setting_password = false;
            lock.clear_input();
            lock.clear_error();
            true
        }
    };
    if changed {
        queue_update(true);
    }
}

pub fn begin_password_setup() {
    {
        let mut lock = lock_state().lock();
        lock.setting_password = true;
        lock.clear_input();
        lock.clear_error();
    }
    queue_update(true);
}

pub(super) fn handle_key(byte: u8) -> bool {
    let update = lock_state().lock().handle_key(byte);
    match update {
        Update::Ignored => false,
        Update::Consumed => true,
        Update::Redraw => {
            queue_update(false);
            true
        }
        Update::FullRedraw => {
            queue_update(true);
            true
        }
    }
}

pub(super) fn handle_mouse(x: i32, y: i32, buttons: u8) -> bool {
    if !is_visible() {
        return false;
    }

    let (click_started, moved, old_cursor) = {
        let mut gui = state().lock();
        let old_cursor = gui.cursor;
        let click_started = buttons & 1 != 0 && gui.mouse_buttons & 1 == 0;
        gui.cursor = (x, y);
        gui.mouse_buttons = buttons;
        gui.dragging = None;
        gui.resizing = None;
        (click_started, old_cursor != (x, y), old_cursor)
    };

    let update = if click_started && point_in_unlock_button(x, y) {
        let mut lock = lock_state().lock();
        if lock.setting_password {
            lock.save_password()
        } else {
            lock.unlock_from_click()
        }
    } else {
        Update::Consumed
    };

    match update {
        Update::FullRedraw => queue_update_at(old_cursor, true),
        Update::Redraw => queue_update_at(old_cursor, false),
        Update::Consumed if moved => queue_update_at(old_cursor, false),
        _ => {}
    }
    true
}

fn card_bounds(screen_width: usize, screen_height: usize) -> (usize, usize, usize, usize) {
    let width = CARD_WIDTH.min(screen_width);
    let height = CARD_HEIGHT.min(screen_height);
    (
        screen_width.saturating_sub(width) / 2,
        screen_height.saturating_sub(height) / 2,
        width,
        height,
    )
}

/// Bounds of the floating clock and greeting band drawn over the wallpaper.
pub(super) fn floating_damage(
    screen_width: usize,
    screen_height: usize,
) -> (usize, usize, usize, usize) {
    let (clock_width, clock_height) = measure_text_ttf(FontId::Bold, CLOCK_FONT_SIZE, "88:88");
    let (greeting_width, greeting_height) =
        measure_text_ttf(FontId::Regular, GREETING_FONT_SIZE, greeting_str());
    let band_height = clock_height + FLOATING_GAP + greeting_height + FLOATING_BOTTOM_MARGIN;
    let card = card_bounds(screen_width, screen_height);
    let top = card.1.saturating_sub(band_height);
    let width = (clock_width.max(greeting_width) + FLOATING_HORIZONTAL_PADDING * 2).min(screen_width);
    (
        screen_width.saturating_sub(width) / 2,
        top,
        width,
        band_height,
    )
}

fn greeting_str() -> &'static str {
    let (hour, _) = rtc_hour_minute();
    match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        18..=22 => "Good evening",
        _ => "Good night",
    }
}

fn current_minute() -> u64 {
    let (hour, minute) = rtc_hour_minute();
    u64::from(hour * 60 + minute)
}

/// True when the floating clock or greeting differs from the last painted one.
pub(super) fn floating_is_stale() -> bool {
    let lock = lock_state().lock();
    lock.drawn_minute != Some(current_minute()) || lock.drawn_greeting != Some(greeting_id())
}

/// True when the lock card's contents differ from the last painted ones.
pub(super) fn card_is_stale() -> bool {
    let lock = lock_state().lock();
    lock.drawn_input_len != Some(lock.input_len)
        || lock.drawn_error_len != Some(lock.error_len)
        || lock.drawn_setting_password != Some(lock.setting_password)
        || lock.drawn_password_mode != Some(lock.password_len == 0)
}

fn greeting_id() -> u8 {
    match greeting_str() {
        "Good morning" => 0,
        "Good afternoon" => 1,
        "Good evening" => 2,
        _ => 3,
    }
}

fn mark_floating_drawn(lock: &mut LockScreenState) {
    lock.drawn_minute = Some(current_minute());
    lock.drawn_greeting = Some(greeting_id());
}

fn mark_card_drawn(lock: &mut LockScreenState) {
    lock.drawn_input_len = Some(lock.input_len);
    lock.drawn_error_len = Some(lock.error_len);
    lock.drawn_setting_password = Some(lock.setting_password);
    lock.drawn_password_mode = Some(lock.password_len == 0);
}

fn unlock_button_bounds(screen_width: usize, screen_height: usize) -> (usize, usize, usize, usize) {
    let card = card_bounds(screen_width, screen_height);
    let width = BUTTON_WIDTH.min(card.2);
    let height = BUTTON_HEIGHT.min(card.3.saturating_sub(BUTTON_TOP));
    (
        card.0 + (card.2 - width) / 2,
        card.1 + BUTTON_TOP,
        width,
        height,
    )
}

fn point_in_unlock_button(x: i32, y: i32) -> bool {
    if x < 0 || y < 0 {
        return false;
    }
    let (width, height) = framebuffer::dimensions().unwrap_or((1280, 800));
    let button = unlock_button_bounds(width, height);
    (x as usize) >= button.0
        && (y as usize) >= button.1
        && (x as usize) < button.0.saturating_add(button.2)
        && (y as usize) < button.1.saturating_add(button.3)
}

fn copy_wallpaper_rect_into(
    wallpaper: &Surface,
    origin_x: usize,
    origin_y: usize,
    target: &mut Surface,
) {
    let src_width = wallpaper.width();
    let src_height = wallpaper.height();
    let dst_width = target.width();
    let dst_height = target.height();
    let src_pixels = wallpaper.pixels();
    let dst_pixels = target.pixels_mut();

    for row in 0..dst_height {
        let sy = origin_y.saturating_add(row);
        if sy >= src_height {
            break;
        }
        let copy_width = dst_width.min(src_width.saturating_sub(origin_x));
        if copy_width == 0 {
            continue;
        }
        let src_start = (sy * src_width + origin_x) * PIXEL_BYTES;
        let dst_start = (row * dst_width) * PIXEL_BYTES;
        let bytes = copy_width * PIXEL_BYTES;
        dst_pixels[dst_start..dst_start + bytes]
            .copy_from_slice(&src_pixels[src_start..src_start + bytes]);
    }
}

/// Draws the floating clock and greeting into a RAM surface seeded from the
/// wallpaper slice and flushes it once to the framebuffer.
pub(super) fn draw_floating(wallpaper: &Surface) {
    let screen_width = wallpaper.width();
    let screen_height = wallpaper.height();
    let bounds = floating_damage(screen_width, screen_height);
    let Some(mut surface) = Surface::new(bounds.2, bounds.3) else {
        return;
    };
    copy_wallpaper_rect_into(wallpaper, bounds.0, bounds.1, &mut surface);

    let (hour, minute) = rtc_hour_minute();
    let clock = [
        b'0' + (hour / 10) as u8,
        b'0' + (hour % 10) as u8,
        b':',
        b'0' + (minute / 10) as u8,
        b'0' + (minute % 10) as u8,
    ];
    let clock_text = core::str::from_utf8(&clock[..5]).unwrap_or("00:00");
    let (clock_width, clock_height) = measure_text_ttf(FontId::Bold, CLOCK_FONT_SIZE, clock_text);
    let clock_x = bounds.2.saturating_sub(clock_width) / 2;
    draw_text_ttf(
        &mut surface,
        clock_x,
        0,
        FontId::Bold,
        CLOCK_FONT_SIZE,
        TEXT,
        clock_text,
    );

    let greeting = greeting_str();
    let (greeting_width, _) = measure_text_ttf(FontId::Regular, GREETING_FONT_SIZE, greeting);
    let greeting_x = bounds.2.saturating_sub(greeting_width) / 2;
    let greeting_y = clock_height + FLOATING_GAP;
    draw_text_ttf(
        &mut surface,
        greeting_x,
        greeting_y,
        FontId::Regular,
        GREETING_FONT_SIZE,
        MUTED,
        greeting,
    );

    let _ = framebuffer::flush_opaque_rect(
        bounds.0,
        bounds.1,
        0,
        0,
        bounds.2,
        bounds.3,
        surface.width(),
        surface.height(),
        surface.pixels(),
    );
    mark_floating_drawn(&mut lock_state().lock());
}

/// Draws the compact lock card (avatar badge, password field, and unlock pill)
/// into a RAM surface and flushes it once to the framebuffer.
pub(super) fn draw_card(screen_width: usize, screen_height: usize) {
    let lock = *lock_state().lock();
    let card = card_bounds(screen_width, screen_height);
    let Some(mut surface) = Surface::new(card.2, card.3) else {
        return;
    };

    // Subtle 1px border around the card body.
    surface.fill_rect(Rect::new(0, 0, card.2, card.3), CARD_BORDER);
    surface.fill_rect(
        Rect::new(1, 1, card.2.saturating_sub(2), card.3.saturating_sub(2)),
        CARD_BACKGROUND,
    );

    // Circular avatar badge for `matej`, centered above the card contents.
    let avatar_x = card.2.saturating_sub(AVATAR_SIZE) / 2;
    let avatar_y = AVATAR_TOP;
    draw_circle(&mut surface, avatar_x, avatar_y, AVATAR_RADIUS, AVATAR_BACKGROUND);
    let (initial_width, initial_height) =
        measure_text_ttf(FontId::SemiBold, AVATAR_INITIAL_FONT_SIZE, "m");
    draw_text_ttf(
        &mut surface,
        avatar_x + AVATAR_RADIUS.saturating_sub(initial_width / 2),
        avatar_y + AVATAR_RADIUS.saturating_sub(initial_height / 2),
        FontId::SemiBold,
        AVATAR_INITIAL_FONT_SIZE,
        AVATAR_TEXT,
        "m",
    );

    if lock.is_locked && lock.password_len == 0 && !lock.setting_password {
        let hint = "Press Enter or Space to unlock";
        let (hint_width, hint_height) = measure_text_ttf(FontId::Regular, LABEL_FONT_SIZE, hint);
        draw_text_ttf(
            &mut surface,
            card.2.saturating_sub(hint_width) / 2,
            INPUT_TOP + INPUT_HEIGHT.saturating_sub(hint_height) / 2,
            FontId::Regular,
            LABEL_FONT_SIZE,
            MUTED,
            hint,
        );
    } else {
        // Clean centered input box with monospace masked glyphs.
        let input_width = INPUT_WIDTH.min(card.2.saturating_sub(24));
        let input_x = card.2.saturating_sub(input_width) / 2;
        surface.fill_rect(
            Rect::new(input_x, INPUT_TOP, input_width, INPUT_HEIGHT),
            CARD_BORDER,
        );
        surface.fill_rect(
            Rect::new(
                input_x + 1,
                INPUT_TOP + 1,
                input_width.saturating_sub(2),
                INPUT_HEIGHT.saturating_sub(2),
            ),
            INPUT_BACKGROUND,
        );
        let masked = [b'*'; PASSWORD_CAPACITY];
        let masked_str = core::str::from_utf8(&masked[..lock.input_len]).unwrap_or("");
        let (masked_width, masked_height) =
            measure_text_ttf(FontId::Mono, MASKED_INPUT_FONT_SIZE, masked_str);
        draw_text_ttf(
            &mut surface,
            input_x + input_width.saturating_sub(masked_width) / 2,
            INPUT_TOP + INPUT_HEIGHT.saturating_sub(masked_height) / 2,
            FontId::Mono,
            MASKED_INPUT_FONT_SIZE,
            TEXT,
            masked_str,
        );
    }

    if lock.error_len != 0 {
        let error_str = core::str::from_utf8(&lock.error_message[..lock.error_len]).unwrap_or("");
        let (error_width, _) = measure_text_ttf(FontId::Regular, LABEL_FONT_SIZE, error_str);
        draw_text_ttf(
            &mut surface,
            card.2.saturating_sub(error_width) / 2,
            ERROR_TOP,
            FontId::Regular,
            LABEL_FONT_SIZE,
            ERROR,
            error_str,
        );
    }

    // Pill-shaped unlock button.
    let button_width = BUTTON_WIDTH.min(card.2);
    let button_height = BUTTON_HEIGHT.min(card.3.saturating_sub(BUTTON_TOP));
    let button_x = (card.2 - button_width) / 2;
    let button_y = BUTTON_TOP;
    surface.fill_rect(
        Rect::new(button_x, button_y, button_width, button_height),
        BUTTON_BACKGROUND,
    );
    let button_label = if lock.setting_password {
        "Save Password"
    } else {
        "Unlock"
    };
    let (label_width, label_height) =
        measure_text_ttf(FontId::SemiBold, BUTTON_FONT_SIZE, button_label);
    draw_text_ttf(
        &mut surface,
        button_x + button_width.saturating_sub(label_width) / 2,
        button_y + button_height.saturating_sub(label_height) / 2,
        FontId::SemiBold,
        BUTTON_FONT_SIZE,
        TEXT,
        button_label,
    );

    let _ = framebuffer::flush_opaque_rect(
        card.0,
        card.1,
        0,
        0,
        card.2,
        card.3,
        surface.width(),
        surface.height(),
        surface.pixels(),
    );
    mark_card_drawn(&mut lock_state().lock());
}

/// Fills an axis-aligned circle into `surface` using its per-row horizontal
/// extent, so the avatar badge looks round without any per-pixel square
/// artifacts.
fn draw_circle(surface: &mut Surface, x: usize, y: usize, radius: usize, color: (u8, u8, u8)) {
    if radius == 0 {
        return;
    }
    for row in 0..radius * 2 {
        let dy = row as i64 - radius as i64 + 1;
        let squared = (radius as i64 * radius as i64 - dy * dy).max(0) as usize;
        let mut chord = 0usize;
        while (chord + 1) * (chord + 1) <= squared {
            chord += 1;
        }
        surface.fill_rect(
            Rect::new(x + radius.saturating_sub(chord), y + row, chord * 2, 1),
            color,
        );
    }
}

pub(super) fn draw_overlay(wallpaper: &Surface) {
    let lock = *lock_state().lock();
    if !lock.is_visible() {
        return;
    }
    draw_floating(wallpaper);
    draw_card(wallpaper.width(), wallpaper.height());
}

pub(super) fn card_damage(
    screen_width: usize,
    screen_height: usize,
) -> (usize, usize, usize, usize) {
    card_bounds(screen_width, screen_height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn passwordless_lock_unlocks_on_enter() {
        let mut lock = LockScreenState::default();
        lock.is_locked = true;

        assert_eq!(lock.handle_key(b'\n'), Update::FullRedraw);
        assert!(!lock.is_locked);
    }

    #[test_case]
    fn wrong_password_is_rejected_and_matching_password_unlocks() {
        let mut lock = LockScreenState::default();
        lock.is_locked = true;
        lock.password[..4].copy_from_slice(b"leaf");
        lock.password_len = 4;

        for byte in b"nope" {
            lock.handle_key(*byte);
        }
        assert_eq!(lock.handle_key(b'\n'), Update::Redraw);
        assert!(lock.is_locked);
        assert_ne!(lock.error_len, 0);

        for byte in b"leaf" {
            lock.handle_key(*byte);
        }
        assert_eq!(lock.handle_key(b'\n'), Update::FullRedraw);
        assert!(!lock.is_locked);
    }

    #[test_case]
    fn saving_an_empty_password_restores_passwordless_unlock() {
        let mut lock = LockScreenState::default();
        lock.password[..4].copy_from_slice(b"leaf");
        lock.password_len = 4;
        lock.setting_password = true;

        assert_eq!(lock.handle_key(b'\n'), Update::FullRedraw);
        assert_eq!(lock.password_len, 0);
        assert!(!lock.setting_password);

        lock.is_locked = true;
        assert_eq!(lock.handle_key(b' '), Update::FullRedraw);
        assert!(!lock.is_locked);
    }
}
