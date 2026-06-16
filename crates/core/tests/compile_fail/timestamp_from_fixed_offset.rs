use bot_core::clock::Timestamp;
use chrono::{FixedOffset, TimeZone};

fn main() {
    let offset = FixedOffset::east_opt(5 * 3600).unwrap();
    let zoned = offset.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
    let _ts = Timestamp::from_utc(zoned);
}
