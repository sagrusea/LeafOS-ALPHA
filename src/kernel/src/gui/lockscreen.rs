use super::compositor::{Rect, Surface};
use super::fonts::{FontId, draw_text_ttf, measure_text_ttf};
use super::renderer::queue_pending_gui_frame;
use super::{backend as framebuffer, state};
use crate::sync::{Mutex, Once};
use crate::time::rtc;
use crate::timer::{TICKS_PER_SECOND, ticks};
use zeroize::{Zeroize, Zeroizing};

mod password;
use password::Password;

const PASSWORD_CAPACITY: usize = 32;
const CARD_WIDTH: usize = 368;
const CARD_HEIGHT: usize = 190;
const CARD_BACKGROUND: (u8, u8, u8) = (24, 37, 53);
const CARD_BORDER: (u8, u8, u8) = (58, 79, 100);
const INPUT_BACKGROUND: (u8, u8, u8) = (13, 22, 34);
const BUTTON_BACKGROUND: (u8, u8, u8) = (116, 227, 197);
const TEXT: (u8, u8, u8) = (234, 243, 252);
const MUTED: (u8, u8, u8) = (148, 168, 188);
const ERROR: (u8, u8, u8) = (244, 126, 132);
const AVATAR_BACKGROUND: (u8, u8, u8) = (43, 125, 112);
const AVATAR_TEXT: (u8, u8, u8) = (234, 243, 252);
fn clock_size(width: usize, height: usize) -> u16 {
    (height / 7).min(width / 4).clamp(32, 96) as u16
}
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Work {
    Idle,
    Queued,
    Running,
    Cancelled,
    Committing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Account {
    Unconfigured,
    Disabled,
    Protected,
    Unavailable,
}

pub struct LockScreenState {
    pub is_locked: bool,
    // Keep only enrollment status in the GUI between attempts.
    account: Account,
    work: Work,
    rotate: bool,
    last_key: u64,
    retry_at: u64,
    failures: u8,
    pub input: [u8; PASSWORD_CAPACITY],
    pub input_len: usize,
    pub setting_password: bool,
    removing: bool,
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
            account: Account::Unconfigured,
            work: Work::Idle,
            rotate: false,
            last_key: 0,
            retry_at: 0,
            failures: 0,
            input: [0; PASSWORD_CAPACITY],
            input_len: 0,
            setting_password: false,
            removing: false,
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
        self.is_locked || self.setting_password || self.removing
    }

    fn clear_input(&mut self) {
        self.input.zeroize();
        self.input_len = 0;
    }

    fn clear_error(&mut self) {
        self.error_message.fill(0);
        self.error_len = 0;
    }

    fn set_error(&mut self, message: &[u8]) {
        self.error_message[..message.len()].copy_from_slice(message);
        self.error_len = message.len();
        self.drawn_error_len = None;
    }

    fn cancel(&mut self) -> Update {
        self.clear_input();
        self.clear_error();
        match self.work {
            Work::Running | Work::Cancelled => self.work = Work::Cancelled,
            Work::Committing => return Update::Consumed,
            _ => self.work = Work::Idle,
        }
        self.removing = false;
        // A new installation cannot cancel its way into the desktop.
        self.setting_password = self.account == Account::Unconfigured;
        Update::FullRedraw
    }

    fn expire(&mut self, now: u64) -> bool {
        if self.input_len > 0 && now.saturating_sub(self.last_key) >= 60 * TICKS_PER_SECOND {
            self.cancel();
            return true;
        }
        false
    }

    fn failed(&mut self, now: u64) {
        let delay = 1u64 << self.failures.min(5);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = now.saturating_add(delay * TICKS_PER_SECOND);
    }

    fn submit(&mut self) -> Update {
        if self.work != Work::Idle || self.account == Account::Unavailable {
            return Update::Consumed;
        }
        let now = ticks();
        if self.expire(now) {
            return Update::FullRedraw;
        }
        if now < self.retry_at {
            self.clear_input();
            self.set_error(b"Please wait before retrying");
            return Update::Redraw;
        }
        if self.input_len == 0 {
            self.set_error(b"Enter a password");
            return Update::Redraw;
        }
        self.work = Work::Queued;
        self.clear_error();
        Update::FullRedraw
    }

    fn handle_key(&mut self, byte: u8) -> Update {
        if !self.is_visible() {
            return Update::Ignored;
        }
        if self.account == Account::Unavailable {
            return Update::Consumed;
        }
        if matches!(byte, 3 | 27) {
            return self.cancel();
        }
        if self.work != Work::Idle {
            return Update::Consumed;
        }
        if self.expire(ticks()) {
            return Update::FullRedraw;
        }
        if byte == b'\n' || byte == b'\r' {
            return self.submit();
        }
        if byte == 8 || byte == 127 {
            if self.input_len == 0 {
                return Update::Consumed;
            }
            self.input_len -= 1;
            self.input[self.input_len].zeroize();
        } else if (0x20..=0x7e).contains(&byte) && self.input_len < PASSWORD_CAPACITY {
            self.input[self.input_len] = byte;
            self.input_len += 1;
        } else {
            return Update::Consumed;
        }
        self.last_key = ticks();
        self.clear_error();
        Update::Redraw
    }
}

pub fn initialize() {
    let password = Password::load();
    let mut lock = lock_state().lock();
    lock.account = match password {
        Ok((account, _)) => account,
        Err(message) => {
            lock.set_error(message);
            Account::Unavailable
        }
    };
    lock.setting_password = lock.account == Account::Unconfigured;
    lock.is_locked = lock.account != Account::Disabled;
    lock.rotate = lock.account == Account::Protected;
    drop(lock);
    super::enable();
    queue_update(true);
}

fn timed<T>(operation: &str, f: impl FnOnce() -> T) -> T {
    let start = ticks();
    let result = f();
    crate::serial_println!(
        "[AUTH] Argon2id {} {} ticks at {} Hz",
        operation,
        ticks().saturating_sub(start),
        TICKS_PER_SECOND
    );
    result
}

// The GUI input task owns hashing and I/O. Neither runs under the IRQ mutex.
pub(crate) fn process_pending() {
    let mut input = Zeroizing::new([0u8; PASSWORD_CAPACITY]);
    let (len, saving, removing, enroll, rotate) = {
        let mut lock = lock_state().lock();
        if lock.expire(ticks()) {
            drop(lock);
            queue_update(true);
            return;
        }
        if lock.work != Work::Queued {
            return;
        }
        lock.work = Work::Running;
        input.copy_from_slice(&lock.input);
        let len = lock.input_len;
        lock.clear_input();
        (
            len,
            lock.setting_password,
            lock.removing,
            lock.account == Account::Unconfigured,
            lock.rotate,
        )
    };
    let result = (|| {
        if !saving {
            let stored = Password::load()?.1.ok_or(b"Cannot read password".as_slice())?;
            timed("verify", || stored.verify(&input[..len]))?;
            if removing {
                {
                    let mut lock = lock_state().lock();
                    if lock.work == Work::Cancelled {
                        return Err(b"Cancelled".as_slice());
                    }
                    lock.work = Work::Committing;
                }
                return Password::disable();
            }
            if !rotate {
                return Ok(());
            }
        }
        // A boot salt can only replace the stored salt after authentication.
        if lock_state().lock().work == Work::Cancelled {
            return Err(b"Cancelled".as_slice());
        }
        let replacement = timed("hash", || Password::create(&input[..len]))?;
        input.zeroize();
        {
            let mut lock = lock_state().lock();
            if lock.work == Work::Cancelled {
                return Err(b"Cancelled".as_slice());
            }
            lock.work = Work::Committing;
        }
        replacement.persist()
    })();
    input.zeroize();
    let mut lock = lock_state().lock();
    let cancelled = lock.work == Work::Cancelled;
    lock.work = Work::Idle;
    match result {
        Err(password::MISMATCH) => {
            lock.failed(ticks());
            lock.set_error(password::MISMATCH);
        }
        _ if cancelled => {}
        Ok(()) => {
            lock.account = if removing { Account::Disabled } else { Account::Protected };
            lock.removing = false;
            lock.rotate = false;
            lock.setting_password = false;
            lock.failures = 0;
            lock.retry_at = 0;
            if !saving || enroll {
                lock.is_locked = false;
            }
            lock.clear_error();
        }
        Err(message) => {
            if lock.is_locked {
                lock.setting_password = enroll;
            }
            lock.set_error(message);
        }
    }
    drop(lock);
    queue_update(true);
}

fn rtc_hour_minute() -> (u32, u32) {
    let (tv_sec, _) = rtc::clock_realtime();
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

pub(crate) fn is_visible() -> bool {
    lock_state().lock().is_visible()
}

fn queue_update(full_redraw: bool) {
    let mut gui = state().lock();
    if full_redraw {
        super::events::cancel_capture(&mut gui);
        gui.dragging = None;
        gui.resizing = None;
        gui.volume = super::volume::Menu::CLOSED;
    }
    queue_pending_gui_frame(&mut gui, full_redraw);
}

pub fn lock_screen() {
    let changed = {
        let mut lock = lock_state().lock();
        if lock.is_locked || lock.account == Account::Disabled || lock.work == Work::Committing {
            false
        } else {
            lock.is_locked = true;
            lock.cancel();
            true
        }
    };
    if changed {
        queue_update(true);
    }
}

pub(super) fn has_password() -> bool {
    lock_state().lock().account == Account::Protected
}

pub fn begin_password_setup() {
    {
        let mut lock = lock_state().lock();
        if lock.is_locked || lock.work != Work::Idle {
            return;
        }
        lock.removing = lock.account == Account::Protected;
        lock.setting_password = !lock.removing;
        lock.clear_input();
        lock.clear_error();
    }
    queue_update(true);
}

pub(crate) fn handle_key(byte: u8) -> bool {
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

    let (click_started, moved) = {
        let mut gui = state().lock();
        let old_cursor = gui.cursor;
        let click_started = buttons & 1 != 0 && gui.mouse_buttons & 1 == 0;
        gui.cursor = (x, y);
        gui.mouse_buttons = buttons;
        gui.dragging = None;
        gui.resizing = None;
        let width = framebuffer::dimensions().unwrap_or((1280, 800)).0;
        let volume =
            gui.volume
                .pointer(width, true, false, (x, y), click_started, buttons & 1 != 0);
        (
            click_started && !volume,
            old_cursor != (x, y) || gui.volume.dirty(),
        )
    };

    let update = if click_started && point_in_unlock_button(x, y) {
        lock_state().lock().submit()
    } else {
        Update::Consumed
    };

    match update {
        Update::FullRedraw => queue_update(true),
        Update::Redraw => queue_update(false),
        Update::Consumed if moved => queue_update(false),
        _ => {}
    }
    true
}

fn card_bounds(screen_width: usize, screen_height: usize) -> (usize, usize, usize, usize) {
    let width = CARD_WIDTH.min(screen_width);
    let height = CARD_HEIGHT.min(screen_height);
    (
        screen_width.saturating_sub(width) / 2,
        (screen_height.saturating_sub(height) / 2 + (screen_height / 9).min(88))
            .min(screen_height.saturating_sub(height)),
        width,
        height,
    )
}

/// Bounds of the floating clock and greeting band drawn over the wallpaper.
pub(super) fn floating_damage(
    screen_width: usize,
    screen_height: usize,
) -> (usize, usize, usize, usize) {
    let (clock_width, clock_height) = measure_text_ttf(
        FontId::Bold,
        clock_size(screen_width, screen_height),
        "88:88",
    );
    let (greeting_width, greeting_height) =
        measure_text_ttf(FontId::Regular, GREETING_FONT_SIZE, greeting_str());
    let band_height = clock_height + FLOATING_GAP + greeting_height + FLOATING_BOTTOM_MARGIN;
    let card = card_bounds(screen_width, screen_height);
    let top = card.1.saturating_sub(band_height);
    let width =
        (clock_width.max(greeting_width) + FLOATING_HORIZONTAL_PADDING * 2).min(screen_width);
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
        || lock.drawn_password_mode != Some(lock.account == Account::Unconfigured)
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
    lock.drawn_password_mode = Some(lock.account == Account::Unconfigured);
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

pub(super) fn copy_wallpaper_rect_into(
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
    let (clock_width, clock_height) = measure_text_ttf(
        FontId::Bold,
        clock_size(screen_width, screen_height),
        clock_text,
    );
    let clock_x = bounds.2.saturating_sub(clock_width) / 2;
    draw_text_ttf(
        &mut surface,
        clock_x,
        0,
        FontId::Bold,
        clock_size(screen_width, screen_height),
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
        TEXT,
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
pub(super) fn draw_card_background(surface: &mut Surface) {
    let (width, height) = (surface.width(), surface.height());
    surface.rounded(Rect::new(0, 0, width, height), 24, CARD_BORDER);
    surface.rounded(
        Rect::new(1, 1, width.saturating_sub(2), height.saturating_sub(2)),
        23,
        CARD_BACKGROUND,
    );
}

pub(super) fn draw_card(wallpaper: &Surface) {
    let (screen_width, screen_height) = (wallpaper.width(), wallpaper.height());
    let (enroll, setting_password, removing, pending, input_len, error_message, error_len) = {
        let lock = lock_state().lock();
        (
            lock.account == Account::Unconfigured,
            lock.setting_password,
            lock.removing,
            lock.work != Work::Idle,
            lock.input_len,
            lock.error_message,
            lock.error_len,
        )
    };
    let card = card_bounds(screen_width, screen_height);
    let Some(mut surface) = Surface::new(card.2, card.3) else {
        return;
    };

    copy_wallpaper_rect_into(wallpaper, card.0, card.1, &mut surface);
    draw_card_background(&mut surface);

    let avatar_x = card.2.saturating_sub(AVATAR_SIZE) / 2;
    let avatar_y = AVATAR_TOP;
    surface.rounded(
        Rect::new(avatar_x, avatar_y, AVATAR_SIZE, AVATAR_SIZE),
        AVATAR_RADIUS,
        AVATAR_BACKGROUND,
    );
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

    {
        // Clean centered input box with monospace masked glyphs.
        let input_width = INPUT_WIDTH.min(card.2.saturating_sub(24));
        let input_x = card.2.saturating_sub(input_width) / 2;
        surface.rounded(
            Rect::new(input_x, INPUT_TOP, input_width, INPUT_HEIGHT),
            14,
            CARD_BORDER,
        );
        surface.rounded(
            Rect::new(
                input_x + 1,
                INPUT_TOP + 1,
                input_width.saturating_sub(2),
                INPUT_HEIGHT.saturating_sub(2),
            ),
            13,
            INPUT_BACKGROUND,
        );
        let masked = [b'*'; PASSWORD_CAPACITY];
        let masked_str = if removing && input_len == 0 && !pending {
            "Current password"
        } else {
            core::str::from_utf8(&masked[..input_len]).unwrap_or("")
        };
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

    if error_len != 0 {
        let error_str = core::str::from_utf8(&error_message[..error_len]).unwrap_or("");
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
    surface.rounded(
        Rect::new(button_x, button_y, button_width, button_height),
        button_height / 2,
        BUTTON_BACKGROUND,
    );
    let button_label = if pending {
        "Please wait..."
    } else if removing {
        "Remove Password"
    } else if enroll {
        "Create Password"
    } else if setting_password {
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
        (13, 36, 42),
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

pub(super) fn draw_overlay(wallpaper: &Surface) {
    if !is_visible() {
        return;
    }
    draw_floating(wallpaper);
    draw_card(wallpaper);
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
    fn removal_needs_input_and_can_be_cancelled() {
        let mut lock = LockScreenState::new();
        lock.account = Account::Protected;
        lock.removing = true;
        assert!(lock.is_visible());
        lock.handle_key(b'\n');
        assert_eq!(lock.work, Work::Idle);
        lock.handle_key(b'x');
        lock.handle_key(b'\n');
        assert_eq!(lock.work, Work::Queued);
        lock.handle_key(27);
        assert!(!lock.is_visible());
        assert!(lock.account == Account::Protected);
        assert_eq!(lock.input, [0; PASSWORD_CAPACITY]);
    }

    #[test_case]
    fn enrollment_cannot_be_bypassed() {
        let mut lock = LockScreenState::new();
        lock.is_locked = true;
        lock.setting_password = true;
        for byte in [b'\n', 27, b'x', 3] {
            lock.handle_key(byte);
            assert!(lock.is_locked && lock.setting_password);
        }
        assert_eq!(lock.input, [0; PASSWORD_CAPACITY]);
        assert_eq!(lock.work, Work::Idle);
        lock.account = Account::Unavailable;
        assert_eq!(lock.submit(), Update::Consumed);
        assert!(lock.is_locked);
    }

    #[test_case]
    fn cancellation_and_timeout_wipe_input() {
        let mut lock = LockScreenState::new();
        lock.is_locked = true;
        lock.setting_password = true;
        for key in [3, 27] {
            lock.handle_key(b'x');
            lock.handle_key(b'\n');
            assert_eq!(lock.work, Work::Queued);
            assert_eq!(lock.handle_key(b'y'), Update::Consumed);
            lock.handle_key(key);
            assert_eq!(lock.work, Work::Idle);
            assert_eq!(lock.input, [0; PASSWORD_CAPACITY]);
        }
        lock.handle_key(b'x');
        assert!(lock.expire(lock.last_key + 60 * TICKS_PER_SECOND));
        assert_eq!(lock.input, [0; PASSWORD_CAPACITY]);
        assert!(lock.is_locked);
    }

    #[test_case]
    fn retries_are_bounded_and_clear_input() {
        let mut lock = LockScreenState::new();
        lock.is_locked = true;
        for delay in [1, 2, 4, 8, 16, 32, 32] {
            let now = ticks();
            lock.failed(now);
            assert_eq!(lock.retry_at - now, delay * TICKS_PER_SECOND);
            lock.handle_key(b'a');
            lock.submit();
            assert_eq!(lock.work, Work::Idle);
            assert_eq!(lock.input, [0; PASSWORD_CAPACITY]);
            assert!(lock.is_locked);
        }
    }
}
