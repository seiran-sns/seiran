//! Mastodon の検索語の日付指定子（`before:`・`after:`・`during:`）。
//!
//! seiran の検索語は指定子を解釈しない（`post_search` のモジュールコメント）が、Mastodon
//! クライアントは日付の条件を検索語の中でしか送れないので、Mastodon 互換 API に限って
//! 検索語から取り出し、時刻の範囲（`PostSearchFilters` の `since`/`until`）に直す。
//!
//! 意味は本家に合わせる。日付はユーザーのタイムゾーン（`users.time_zone`、未記録なら UTC）
//! の暦の日付で、`before:` も `after:` もその日を含まない。`during:` はその日だけ。値は
//! `YYYY-MM-DD` のほか、時差つきの RFC 3339 の時刻と、数字だけのエポックミリ秒も受け付ける
//! （本家の値は Elasticsearch にそのまま渡り、これらも日付として通る）。日付として読めない
//! 値・先頭に `-`/`+` の付いた指定子はただの語として残す。

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use seiran_common::repository::post_search::PostSearchFilters;

/// 指定子の値が表す時刻の区間 `[start, end)`。日付ならその日の始まりから翌日の始まりまで、
/// 時刻なら1ミリ秒の幅（本家の `gt`/`lte` が時刻をそのまま比べるのと同じになる）。
fn value_span(value: &str, tz: Tz) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        let t = DateTime::from_timestamp_millis(value.parse().ok()?)?;
        return Some((t, t + Duration::milliseconds(1)));
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(value) {
        let t = t.with_timezone(&Utc);
        return Some((t, t + Duration::milliseconds(1)));
    }
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
    Some((day_start(date, tz)?, day_start(date.succ_opt()?, tz)?))
}

/// `tz` での `date` の始まりの時刻。0時が夏時間への切り替えで飛ぶ地域では、その日の最初に
/// ある時刻（切り替わった後の時刻）にする。
fn day_start(date: NaiveDate, tz: Tz) -> Option<DateTime<Utc>> {
    (0..24).find_map(|hour| {
        tz.from_local_datetime(&date.and_hms_opt(hour, 0, 0)?)
            .earliest()
            .map(|t| t.with_timezone(&Utc))
    })
}

/// 引用符の外で空白区切りにした語のうち日付指定子を取り除いて `filters` の時刻の範囲に
/// 重ね（複数の指定子は AND）、残りの検索語を返す。
pub fn extract_date_operators(query: &str, tz: Tz, filters: &mut PostSearchFilters) -> String {
    let mut rest = String::with_capacity(query.len());
    for word in split_outside_quotes(query) {
        let span = word.split_once(':').and_then(|(prefix, value)| {
            let prefix = prefix.to_ascii_lowercase();
            let (start, end) = value_span(value, tz)?;
            match prefix.as_str() {
                "before" => Some((None, Some(start))),
                "after" => Some((Some(end), None)),
                "during" => Some((Some(start), Some(end))),
                _ => None,
            }
        });
        match span {
            Some((since, until)) => filters.narrow_time_range(since, until),
            None => {
                if !rest.is_empty() {
                    rest.push(' ');
                }
                rest.push_str(word);
            }
        }
    }
    rest
}

/// 引用符（`\` で逃がしたものを除く）の外の空白で区切る。引用符で囲んだ語句は1語として残す。
fn split_outside_quotes(query: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = None;
    let mut quoted = false;
    let mut escaped = false;
    for (i, ch) in query.char_indices() {
        if ch.is_whitespace() && !quoted {
            if let Some(s) = start.take() {
                words.push(&query[s..i]);
            }
            escaped = false;
            continue;
        }
        start.get_or_insert(i);
        match ch {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => quoted = !quoted,
            _ => escaped = false,
        }
    }
    if let Some(s) = start {
        words.push(&query[s..]);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    /// `(残りの検索語, since, until)`
    fn extract(query: &str, tz: &str) -> (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
        let mut filters = PostSearchFilters::default();
        let rest = extract_date_operators(query, tz.parse().unwrap(), &mut filters);
        (rest, filters.since, filters.until)
    }

    #[test]
    fn dates_are_days_in_the_users_time_zone() {
        assert_eq!(
            extract("猫 after:2026-11-01 before:2026-11-05", "Asia/Tokyo"),
            (
                "猫".to_owned(),
                Some(utc("2026-11-01T15:00:00Z")),
                Some(utc("2026-11-04T15:00:00Z")),
            )
        );
    }

    #[test]
    fn during_is_that_day_only() {
        assert_eq!(
            extract("during:2026-11-01", "UTC"),
            (
                String::new(),
                Some(utc("2026-11-01T00:00:00Z")),
                Some(utc("2026-11-02T00:00:00Z")),
            )
        );
    }

    #[test]
    fn day_length_follows_daylight_saving_changes() {
        let (_, since, until) = extract("during:2026-11-01", "America/Los_Angeles");
        assert_eq!(since, Some(utc("2026-11-01T07:00:00Z")));
        assert_eq!(until, Some(utc("2026-11-02T08:00:00Z")));
    }

    #[test]
    fn day_starts_after_a_midnight_gap() {
        // サンティアゴは 2026-09-06 の 0時に夏時間へ切り替わり、その日は 1時から始まる。
        let (_, since, _) = extract("during:2026-09-06", "America/Santiago");
        assert_eq!(since, Some(utc("2026-09-06T04:00:00Z")));
    }

    #[test]
    fn times_and_epoch_millis_are_exact() {
        let (_, since, until) = extract(
            "after:2026-11-01T12:00:00+09:00 before:1793000000000",
            "UTC",
        );
        assert_eq!(since, Some(utc("2026-11-01T03:00:00.001Z")));
        assert_eq!(
            until,
            Some(DateTime::from_timestamp_millis(1_793_000_000_000).unwrap())
        );
    }

    #[test]
    fn non_dates_quoted_and_prefixed_words_stay_in_the_query() {
        let query = r#""meet after:2026-11-01" after:tomorrow -before:2026-11-01 from:me"#;
        assert_eq!(extract(query, "UTC"), (query.to_owned(), None, None));
    }

    #[test]
    fn prefixes_ignore_case_and_repeated_operators_intersect() {
        let (_, since, until) = extract(
            "AFTER:2026-11-01 after:2026-11-03 Before:2026-11-10 before:2026-11-08",
            "UTC",
        );
        assert_eq!(since, Some(utc("2026-11-04T00:00:00Z")));
        assert_eq!(until, Some(utc("2026-11-08T00:00:00Z")));
    }
}
