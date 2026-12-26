//! Zamanlayıcı: belirlenen saatte kuyruğu başlatır, belirlenen saatte duraklatır.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Datelike, Local, NaiveDateTime, NaiveTime, TimeDelta};
use parking_lot::Mutex;

use crate::queue::{AppEvent, Core};

/// Durdurma saati kaçırıldıysa (uyku) geç kapatma yapılmaz.
const GRACE: TimeDelta = TimeDelta::minutes(3);

/// Kuyruk başına son çalışan (başlatma, durdurma) anı: aynı olay iki kez tetiklenmesin
#[derive(Default)]
pub struct Fired(Mutex<HashMap<String, (Option<NaiveDateTime>, Option<NaiveDateTime>)>>);

#[derive(Debug, Default, PartialEq)]
struct Due {
    start: Option<NaiveDateTime>,
    stop: Option<NaiveDateTime>,
}

/// Şu an ne yapılmalı? Aralık başladığı güne aittir: "yalnız Cuma 23:00–06:00" Cumartesi 06:00'da
/// durur. Başlangıç aralık boyunca geçerlidir: uygulama geç açıldıysa da kuyruk başlar.
fn due(start: &str, stop: &str, days: &[u8], now: NaiveDateTime) -> Due {
    let time = |t: &str| NaiveTime::parse_from_str(t.trim(), "%H:%M").ok();
    let (start, stop) = (time(start), time(stop));
    let overnight = matches!((start, stop), (Some(a), Some(b)) if b <= a);
    let mut due = Due::default();
    for back in [1, 0] {
        let day = now.date() - TimeDelta::days(back);
        if !days.contains(&(day.weekday().num_days_from_sunday() as u8)) {
            continue;
        }
        let start_at = start.map(|t| day.and_time(t));
        let stop_at = stop.map(|t| day.and_time(t) + TimeDelta::days(overnight as i64));
        if let Some(at) = start_at.filter(|at| now >= *at && now < stop_at.unwrap_or(*at + GRACE)) {
            due.start = Some(at);
        }
        if let Some(at) = stop_at.filter(|at| now >= *at && now < *at + GRACE) {
            due.stop = Some(at);
        }
    }
    due
}

impl Core {
    pub async fn run_scheduler(self: Arc<Self>) {
        loop {
            self.scheduler_tick(Local::now().naive_local());
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    }

    fn scheduler_tick(self: &Arc<Self>, now: NaiveDateTime) {
        // Ana kuyruğun zamanlayıcısı genel ayarlardadır ve bütün kuyrukları yönetir
        let general = self.store.with_settings(|s| {
            s.scheduler_enabled.then(|| {
                (None, due(&s.schedule_start_time, &s.schedule_stop_time, &s.schedule_days, now), s.scheduler_after_stop.clone())
            })
        });
        let queues = self.store.queues().into_iter().filter(|q| q.scheduler_enabled);
        let own = queues.map(|q| (Some(q.id), due(&q.start_time, &q.stop_time, &q.days, now), q.after_stop));
        for (queue, due, action) in general.into_iter().chain(own) {
            let (start, stop) = {
                let mut all = self.scheduler.0.lock();
                let fired = all.entry(queue.clone().unwrap_or_default()).or_default();
                let start = due.start.is_some() && fired.0 != due.start;
                let stop = due.stop.is_some() && fired.1 != due.stop;
                if start {
                    fired.0 = due.start;
                }
                if stop {
                    fired.1 = due.stop;
                }
                (start, stop)
            };
            if start {
                self.start_all(queue.as_deref());
            }
            if stop {
                self.pause_all(queue.as_deref());
                if !matches!(action.as_str(), "" | "nothing") {
                    self.emit(AppEvent::SchedulerAction(action));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 12, day).unwrap().and_hms_opt(hour, minute, 20).unwrap()
    }

    #[test]
    fn windows() {
        // 25 Aralık 2026 = Cuma
        let friday = |now| due("23:00", "06:00", &[5], now);
        assert!(friday(at(25, 23, 0)).start.is_some());
        assert!(friday(at(26, 6, 0)).stop.is_some());
        assert_eq!(friday(at(26, 2, 0)).start, friday(at(25, 23, 0)).start);
        assert_eq!(friday(at(26, 23, 0)), Due::default());
        assert_eq!(friday(at(27, 6, 0)), Due::default());
        let every = [0, 1, 2, 3, 4, 5, 6];
        assert!(due("02:00", "08:00", &every, at(27, 3, 0)).start.is_some());
        assert_eq!(due("02:00", "08:00", &every, at(27, 9, 0)), Due::default());
        assert!(due("02:00", "", &every, at(27, 2, 0)).start.is_some());
        assert_eq!(due("02:00", "", &every, at(27, 3, 0)), Due::default());
    }
}
