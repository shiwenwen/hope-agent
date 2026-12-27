use super::words::*;
use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};
use ha_core::cron::{
    compute_next_run, parse_flexible_timestamp, parse_timezone, validate_schedule, CronSchedule,
};

fn simple_clock(expression: &str) -> Option<(Vec<&str>, NaiveTime)> {
    let fields: Vec<_> = expression.split_whitespace().collect();
    if !(6..=7).contains(&fields.len()) {
        return None;
    }
    let time = NaiveTime::from_hms_opt(
        fields[2].parse().ok()?,
        fields[1].parse().ok()?,
        fields[0].parse().ok()?,
    )?;
    Some((fields, time))
}

pub(super) fn when(schedule: &CronSchedule, date: DateTime<Utc>) -> String {
    let format = if date.second() == 0 {
        "%Y-%m-%d %H:%M"
    } else {
        "%Y-%m-%d %H:%M:%S"
    };
    if let CronSchedule::Cron { timezone, .. } = schedule {
        let zone = timezone.as_deref().unwrap_or("UTC");
        if let Some(tz) = parse_timezone(zone) {
            return format!("{} {zone}", date.with_timezone(&tz).format(format));
        }
        return format!("{} UTC", date.format(format));
    }
    let local = date.with_timezone(&Local);
    format!("{} {}", local.format(format), local.offset())
}

// Use the same Sunday-based numbers as the scheduler and the desktop form.
// Other cron syntax remains literal: a range with a step must not look daily.
fn weekday_text(field: &str) -> String {
    let upper = field.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "MON-FRI" | "MON,TUE,WED,THU,FRI" | "2-6" | "2,3,4,5,6"
    ) {
        return weekdays().into();
    }
    let names = super::super::menu::tr([
        "周日 周一 周二 周三 周四 周五 周六",
        "週日 週一 週二 週三 週四 週五 週六",
        "Sun Mon Tue Wed Thu Fri Sat",
        "日 月 火 水 木 金 土",
        "일 월 화 수 목 금 토",
        "Dom Lun Mar Mié Jue Vie Sáb",
        "Dom Seg Ter Qua Qui Sex Sáb",
        "Вс Пн Вт Ср Чт Пт Сб",
        "الأحد الاثنين الثلاثاء الأربعاء الخميس الجمعة السبت",
        "Paz Pzt Sal Çar Per Cum Cmt",
        "CN T2 T3 T4 T5 T6 T7",
        "Ahd Isn Sel Rab Kha Jum Sab",
    ]);
    let labels = upper.split(',').map(|part| {
        let day = match part {
            "1" | "SUN" => 0,
            "2" | "MON" => 1,
            "3" | "TUE" => 2,
            "4" | "WED" => 3,
            "5" | "THU" => 4,
            "6" | "FRI" => 5,
            "7" | "SAT" => 6,
            _ => return None,
        };
        names.split_whitespace().nth(day)
    });
    match labels.collect::<Option<Vec<_>>>() {
        Some(days) => days.join(", "),
        None => field.to_owned(),
    }
}

pub(super) fn display(schedule: &CronSchedule) -> String {
    match schedule {
        CronSchedule::At { timestamp } => parse_flexible_timestamp(timestamp)
            .map(|date| when(schedule, date))
            .unwrap_or_else(|| "—".into()),
        CronSchedule::Every { interval_ms, .. } if interval_ms % 60_000 == 0 => {
            format!("{} {} min", every(), interval_ms / 60_000)
        }
        CronSchedule::Every { interval_ms, .. } => format!("{} {} ms", every(), interval_ms),
        CronSchedule::Cron {
            expression,
            timezone,
        } => {
            let zone = timezone.as_deref().unwrap_or("UTC");
            if let Some((parts, time)) = simple_clock(expression) {
                let days = match &parts[3..] {
                    ["*", "*", "*"]
                    | ["*", "*", "*", "*"]
                    | ["*", "*", "?"]
                    | ["*", "*", "?", "*"] => daily().to_string(),
                    ["*" | "?", "*", days] | ["*" | "?", "*", days, "*"] => weekday_text(days),
                    _ => parts[3..].join(" "),
                };
                let clock = time.format(if time.second() == 0 {
                    "%H:%M"
                } else {
                    "%H:%M:%S"
                });
                format!("{days} · {clock} {zone}")
            } else {
                format!("{expression} · {zone}")
            }
        }
    }
}

pub(super) fn options(schedule: &CronSchedule) -> (&'static [&'static str], &'static str) {
    match schedule {
        CronSchedule::At { .. } => (&["+30m", "+1h", "+24h"], "YYYY-MM-DD HH:mm"),
        CronSchedule::Every { .. } => (&["30m", "1h", "2h"], "90m"),
        CronSchedule::Cron { expression, .. } if simple_clock(expression).is_some() => {
            (&["08:00", "12:00", "18:00"], "HH:mm")
        }
        CronSchedule::Cron { .. } => (&[], ""),
    }
}

fn time(value: &str) -> Option<NaiveTime> {
    if value.len() != 5 {
        return None;
    }
    NaiveTime::parse_from_str(value, "%H:%M").ok()
}

/// Keep the schedule type, interval anchor, calendar fields and IANA zone.
/// Refuse to collapse lists, ranges or stepped clock fields to one occurrence.
pub(super) fn change(
    schedule: &CronSchedule,
    value: &str,
    now: DateTime<Utc>,
) -> Option<CronSchedule> {
    let next = match schedule {
        CronSchedule::At { timestamp } => {
            let original = parse_flexible_timestamp(timestamp)?;
            let next = match value {
                "+30m" => original.checked_add_signed(Duration::minutes(30))?,
                "+1h" => original.checked_add_signed(Duration::hours(1))?,
                "+24h" => original.checked_add_signed(Duration::hours(24))?,
                _ => {
                    let local = if let Some(t) = time(value) {
                        original.with_timezone(&Local).date_naive().and_time(t)
                    } else {
                        if value.len() != 16 {
                            return None;
                        }
                        NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M").ok()?
                    };
                    // Neither non-existent spring times nor ambiguous fall times
                    // should silently select a different instant.
                    Local
                        .from_local_datetime(&local)
                        .single()?
                        .with_timezone(&Utc)
                }
            };
            if next == original {
                return None;
            }
            CronSchedule::At {
                timestamp: next.to_rfc3339(),
            }
        }
        CronSchedule::Every {
            interval_ms,
            start_at,
        } => {
            let minutes = if let Some(n) = value.strip_suffix('h') {
                n.parse::<u64>().ok()?.checked_mul(60)?
            } else {
                value.strip_suffix('m')?.parse::<u64>().ok()?
            };
            let ms = minutes.checked_mul(60_000)?;
            if *interval_ms == ms {
                return None;
            }
            // Check the actual calendar range before computing the next run.
            now.checked_add_signed(Duration::try_milliseconds(i64::try_from(ms).ok()?)?)?;
            CronSchedule::Every {
                interval_ms: ms,
                start_at: start_at.clone(),
            }
        }
        CronSchedule::Cron {
            expression,
            timezone,
        } => {
            let (parts, original) = simple_clock(expression)?;
            let next = time(value)?;
            if next.hour() == original.hour() && next.minute() == original.minute() {
                return None;
            }
            CronSchedule::Cron {
                expression: format!(
                    "{} {} {} {}",
                    parts[0],
                    next.minute(),
                    next.hour(),
                    parts[3..].join(" ")
                ),
                timezone: timezone.clone(),
            }
        }
    };
    validate_schedule(&next).ok()?;
    compute_next_run(&next, &now)?;
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        "2026-12-20T01:00:00Z".parse().unwrap()
    }

    #[test]
    fn desktop_weekdays_match_the_scheduler_and_phone_display() {
        for (days, date) in [
            ("1", "2026-12-20"),
            ("2", "2026-12-21"),
            ("7", "2026-12-26"),
            ("2-6", "2026-12-21"),
            ("2,3,4,5,6", "2026-12-21"),
        ] {
            let schedule = CronSchedule::Cron {
                expression: format!("0 7 8 * * {days}"),
                timezone: None,
            };
            assert_eq!(
                compute_next_run(&schedule, &now()).unwrap().to_rfc3339(),
                format!("{date}T08:07:00+00:00")
            );
            assert_eq!(
                display(&schedule),
                format!("{} · 08:07 UTC", weekday_text(days))
            );
        }
        for days in ["MON-FRI", "2-6", "2,3,4,5,6"] {
            assert_eq!(weekday_text(days), weekdays());
        }
        assert_eq!(weekday_text("1"), weekday_text("Sun"));
        assert_eq!(weekday_text("2"), weekday_text("MON"));
        assert_eq!(weekday_text("7"), weekday_text("sat"));
        assert_eq!(weekday_text("MON-FRI/2"), "MON-FRI/2");
    }

    #[test]
    fn calendar_zone_seconds_and_weekdays_survive() {
        let schedule = CronSchedule::Cron {
            expression: "15 30 7 * * MON-FRI *".into(),
            timezone: Some("Asia/Shanghai".into()),
        };
        let next = change(&schedule, "09:45", now()).unwrap();
        assert!(
            matches!(&next, CronSchedule::Cron { expression, timezone } if expression == "15 45 9 * * MON-FRI *" && timezone.as_deref() == Some("Asia/Shanghai"))
        );
        assert_eq!(
            compute_next_run(&next, &now()).unwrap().to_rfc3339(),
            "2026-12-21T01:45:15+00:00"
        );
        assert!(display(&next).contains(weekdays()));
        assert!(display(&next).contains("09:45:15 Asia/Shanghai"));
        for value in ["24:00", "09:60", "07:30", "17:30 x"] {
            assert!(change(&schedule, value, now()).is_none());
        }
        for expression in ["0 */10 * * * *", "0 0 1,9 * * *", "0 0 9-17 * * *", "* * *"] {
            let complex = CronSchedule::Cron {
                expression: expression.into(),
                timezone: None,
            };
            assert!(change(&complex, "07:15", now()).is_none());
            assert!(options(&complex).0.is_empty());
        }
    }

    #[test]
    fn one_shot_and_interval_never_persist_invalid_times() {
        let at = CronSchedule::At {
            timestamp: "2026-12-20T10:00:00+0800".into(),
        };
        let later = change(&at, "+30m", now()).unwrap();
        assert_eq!(
            compute_next_run(&later, &now()),
            Some(now() + Duration::minutes(90))
        );
        assert!(change(&at, "2001-01-01 10:00", now()).is_none());
        assert!(change(&at, "2030-01-01 15:55", now()).is_some());
        let interval = CronSchedule::Every {
            interval_ms: 60_000,
            start_at: Some(now().to_rfc3339()),
        };
        assert!(matches!(
            change(&interval, "90m", now()),
            Some(CronSchedule::Every {
                interval_ms: 5_400_000,
                start_at: Some(_)
            })
        ));
        for invalid in [
            "0m",
            "1m",
            "3s",
            "18446744073709551615h",
            "100000000000000m",
            "-2h",
        ] {
            assert!(change(&interval, invalid, now()).is_none());
        }
    }
}
