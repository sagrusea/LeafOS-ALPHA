use x86_64::instructions::{interrupts, port::Port};

const CMOS_ADDRESS: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;

const REG_SECONDS: u8 = 0x00;
const REG_MINUTES: u8 = 0x02;
const REG_HOURS: u8 = 0x04;
const REG_DAY: u8 = 0x07;
const REG_MONTH: u8 = 0x08;
const REG_YEAR: u8 = 0x09;
const REG_STATUS_A: u8 = 0x0a;
const REG_STATUS_B: u8 = 0x0b;
const REG_CENTURY: u8 = 0x32;

const STATUS_A_UIP: u8 = 0x80;
const STATUS_B_24H: u8 = 0x02;
const STATUS_B_BINARY: u8 = 0x04;

const UIP_WAIT_LIMIT: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtcDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

fn read_register(reg: u8) -> u8 {
    let mut address = Port::<u8>::new(CMOS_ADDRESS);
    let mut data = Port::<u8>::new(CMOS_DATA);
    unsafe {
        // Keep NMI enabled (bit 7 = 0).
        address.write(reg & 0x7f);
        data.read()
    }
}

fn update_in_progress() -> bool {
    read_register(REG_STATUS_A) & STATUS_A_UIP != 0
}

fn wait_for_update_clear() {
    for _ in 0..UIP_WAIT_LIMIT {
        if !update_in_progress() {
            return;
        }
        core::hint::spin_loop();
    }
}

fn bcd_to_binary(value: u8) -> u8 {
    ((value >> 4) * 10) + (value & 0x0f)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RawRtc {
    second: u8,
    minute: u8,
    hour: u8,
    day: u8,
    month: u8,
    year: u8,
    century: u8,
    status_b: u8,
}

fn read_raw() -> RawRtc {
    wait_for_update_clear();
    RawRtc {
        second: read_register(REG_SECONDS),
        minute: read_register(REG_MINUTES),
        hour: read_register(REG_HOURS),
        day: read_register(REG_DAY),
        month: read_register(REG_MONTH),
        year: read_register(REG_YEAR),
        century: read_register(REG_CENTURY),
        status_b: read_register(REG_STATUS_B),
    }
}

/// Read the current UTC date and time from the x86_64 CMOS RTC.
pub fn read_datetime() -> RtcDateTime {
    let raw = interrupts::without_interrupts(|| {
        let mut last = read_raw();
        for _ in 0..16 {
            let current = read_raw();
            if current == last {
                return current;
            }
            last = current;
        }
        last
    });

    let mut second = raw.second;
    let mut minute = raw.minute;
    let mut hour = raw.hour;
    let mut day = raw.day;
    let mut month = raw.month;
    let mut year = raw.year;
    let mut century = raw.century;

    let is_pm = hour & 0x80 != 0;
    if raw.status_b & STATUS_B_BINARY == 0 {
        second = bcd_to_binary(second);
        minute = bcd_to_binary(minute);
        hour = bcd_to_binary(hour & 0x7f);
        day = bcd_to_binary(day);
        month = bcd_to_binary(month);
        year = bcd_to_binary(year);
        century = bcd_to_binary(century);
    } else {
        hour &= 0x7f;
    }

    if raw.status_b & STATUS_B_24H == 0 && is_pm {
        hour = (hour % 12) + 12;
    } else if raw.status_b & STATUS_B_24H == 0 && hour == 12 {
        hour = 0;
    }

    let full_year = if (19..=21).contains(&century) {
        u16::from(century) * 100 + u16::from(year)
    } else {
        2000 + u16::from(year)
    };

    RtcDateTime {
        year: full_year,
        month,
        day,
        hour,
        minute,
        second,
    }
}

/// Convert a civil Gregorian date to days since 1970-01-01.
/// Uses Howard Hinnant's exact civil-from-days inverse algorithm.
pub fn days_from_civil(year: i64, month: u8, day: u8) -> i64 {
    let m = i64::from(month);
    let d = i64::from(day);
    let y = year - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Convert an `RtcDateTime` to Unix epoch seconds (UTC).
pub fn datetime_to_unix(dt: RtcDateTime) -> i64 {
    let days = days_from_civil(i64::from(dt.year), dt.month, dt.day);
    days * 86_400 + i64::from(dt.hour) * 3_600 + i64::from(dt.minute) * 60 + i64::from(dt.second)
}

/// Read the current wall-clock time as Unix epoch seconds.
pub fn unix_timestamp() -> i64 {
    datetime_to_unix(read_datetime())
}

/// Return `(tv_sec, tv_nsec)` for `CLOCK_REALTIME` backed by the CMOS RTC.
pub fn clock_realtime() -> (i64, i64) {
    let secs = unix_timestamp();
    let ticks = crate::timer::ticks();
    let nsec = ((ticks % crate::timer::TICKS_PER_SECOND)
        * (1_000_000_000 / crate::timer::TICKS_PER_SECOND)) as i64;
    (secs, nsec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn civil_date_conversion_matches_unix_epoch_anchors() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(
            datetime_to_unix(RtcDateTime {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }),
            0
        );
        assert_eq!(
            datetime_to_unix(RtcDateTime {
                year: 2026,
                month: 12,
                day: 22,
                hour: 14,
                minute: 14,
                second: 30,
            }),
            1_797_948_870
        );
    }

    #[test_case]
    fn bcd_decoding_handles_decimal_digits() {
        assert_eq!(bcd_to_binary(0x00), 0);
        assert_eq!(bcd_to_binary(0x23), 23);
        assert_eq!(bcd_to_binary(0x59), 59);
    }
}
