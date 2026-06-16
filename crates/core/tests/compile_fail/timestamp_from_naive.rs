use bot_core::clock::Timestamp;
use chrono::NaiveDate;

fn main() {
    let naive = NaiveDate::from_ymd_opt(2024, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let _ts = Timestamp::from_utc(naive);
}
