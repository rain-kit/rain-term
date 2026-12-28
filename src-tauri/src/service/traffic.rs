//! 隧道流量：每秒计算速率，按天累计到 tunnel_traffic.json。

mod usage;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use chrono::Local;
use serde::Serialize;
use tokio::time::Instant;

use crate::core::stats::{Collector, Totals};
use crate::model::tunnel::{Traffic, TunnelTraffic};
pub use usage::{UsageStore, UsageView};

/// 与前端流量图的点数一致。
const HISTORY_SIZE: usize = 90;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct TrafficPoint {
    /// 毫秒时间戳。
    pub t: i64,
    pub up: u64,
    pub down: u64,
}

/// 从启动到停止持有同一个实例的计数器，即使整个生命周期都落在两次采样之间。
struct Last {
    stats: Arc<Collector>,
    totals: Totals,
}

impl Last {
    fn take_delta(&mut self) -> (u64, u64) {
        let prev = std::mem::replace(&mut self.totals, self.stats.totals());
        (
            self.totals.up.saturating_sub(prev.up),
            self.totals.down.saturating_sub(prev.down),
        )
    }
}

#[derive(Default)]
struct State {
    last: HashMap<String, Last>,
    at: Option<Instant>,
    current: Traffic,
    history: VecDeque<TrafficPoint>,
    idle_pushes_left: usize,
}

/// 每秒计算一次各隧道速率，并把新增流量记入每日统计。
pub struct TrafficService {
    state: Mutex<State>,
    usage: UsageStore,
}

impl TrafficService {
    pub fn new(usage: UsageStore) -> Self {
        TrafficService {
            state: Mutex::new(State::default()),
            usage,
        }
    }

    /// 启停和采样在同一把锁内更新基线，不使用可能已经过期的运行列表快照。
    pub(super) fn started(&self, id: &str, stats: &Arc<Collector>) {
        let mut st = self.state.lock().unwrap();
        if st
            .last
            .get(id)
            .is_some_and(|l| Arc::ptr_eq(&l.stats, stats))
        {
            return;
        }
        if let Some(old) = st.last.insert(
            id.to_owned(),
            Last {
                stats: stats.clone(),
                totals: Totals::default(),
            },
        ) {
            self.settle(id, old);
        }
    }

    pub(super) fn stopped(&self, id: &str, stats: &Arc<Collector>) {
        let mut st = self.state.lock().unwrap();
        if st
            .last
            .get(id)
            .is_some_and(|l| Arc::ptr_eq(&l.stats, stats))
        {
            self.settle(id, st.last.remove(id).unwrap());
        }
    }

    fn settle(&self, id: &str, mut last: Last) {
        let (up, down) = last.take_delta();
        self.usage
            .add(Local::now().date_naive(), [(id.to_owned(), up, down)]);
    }

    /// 每秒更新历史，停止后继续推送零值，直到最后一个运行中的样本移出图表。
    pub fn sample(&self) -> Option<Traffic> {
        let mut st = self.state.lock().unwrap();
        let now = Instant::now();
        let time = Local::now();
        let elapsed = st
            .at
            .map(|t| now.duration_since(t).as_secs_f64())
            .filter(|e| *e > 0.0)
            .unwrap_or(1.0);
        let mut tr = Traffic {
            time: Some(time),
            ..Default::default()
        };
        let mut added = Vec::new();
        for (id, last) in &mut st.last {
            let (up, down) = last.take_delta();
            let totals = last.totals;
            added.push((id.clone(), up, down));
            let tt = TunnelTraffic {
                up: (up as f64 / elapsed) as u64,
                down: (down as f64 / elapsed) as u64,
                total_up: totals.up,
                total_down: totals.down,
                active: totals.active,
            };
            tr.up += tt.up;
            tr.down += tt.down;
            tr.total_up += tt.total_up;
            tr.total_down += tt.total_down;
            tr.active += tt.active;
            tr.tunnels.insert(id.clone(), tt);
        }
        self.usage.add(time.date_naive(), added);
        st.at = Some(now);
        st.current = tr.clone();
        let t = time.timestamp_millis();
        st.history
            .retain(|p| p.t > t - HISTORY_SIZE as i64 * 1000 && p.t <= t);
        if st.history.len() >= HISTORY_SIZE {
            st.history.pop_front();
        }
        st.history.push_back(TrafficPoint {
            t,
            up: tr.up,
            down: tr.down,
        });
        if !tr.tunnels.is_empty() {
            st.idle_pushes_left = HISTORY_SIZE;
        } else if st.idle_pushes_left > 0 {
            st.idle_pushes_left -= 1;
        } else {
            return None;
        }
        Some(tr)
    }

    /// 最近 90 秒的总速率，窗口重新打开后用来恢复流量图。
    pub fn history(&self) -> Vec<TrafficPoint> {
        self.state.lock().unwrap().history.iter().copied().collect()
    }

    /// 最近一次采样结果，页面初次打开时使用，之后靠 tunnel:traffic 事件更新。
    pub fn current(&self) -> Traffic {
        self.state.lock().unwrap().current.clone()
    }

    /// 累计流量和最近 days 天的每日流量。
    pub fn usage(&self, days: u64) -> UsageView {
        self.usage.view(Local::now().date_naive(), days)
    }

    /// 删除隧道时一并删除它的流量记录。
    pub fn remove(&self, id: &str) {
        let mut st = self.state.lock().unwrap();
        st.last.remove(id);
        let tr = &mut st.current;
        if let Some(old) = tr.tunnels.remove(id) {
            tr.up -= old.up;
            tr.down -= old.down;
            tr.total_up -= old.total_up;
            tr.total_down -= old.total_down;
            tr.active -= old.active;
        }
        self.usage.remove(id);
    }

    pub fn save_usage(&self) {
        self.usage.save(Local::now().date_naive());
    }

    /// 退出前调用：即使等待停止超时，也结算仍登记的实例。
    pub fn flush(&self) {
        let mut st = self.state.lock().unwrap();
        for (id, last) in st.last.drain() {
            self.settle(&id, last);
        }
        drop(st);
        self.save_usage();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> (TrafficService, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("rt-traffic-{}", crate::util::new_id()));
        (
            TrafficService::new(UsageStore::open(dir.join("tunnel_traffic.json"))),
            dir,
        )
    }

    fn total(s: &TrafficService, id: &str) -> (u64, u64) {
        s.usage(1)
            .tunnels
            .get(id)
            .map(|u| (u.total.up, u.total.down))
            .unwrap_or_default()
    }

    #[test]
    fn usage_counts_every_byte() {
        let (s, dir) = service();
        let c = Collector::new();
        let conn = c.open("local", "a", "b", || {});
        conn.add_up(5);
        conn.add_down(7);
        s.started("t", &c);
        s.sample();
        assert_eq!(total(&s, "t"), (5, 7), "启动后首次采样前的流量也要记上");

        conn.add_up(1);
        s.sample();
        assert_eq!(total(&s, "t"), (6, 7));

        // 重启：旧实例在停止前又传了数据，新实例从零开始。
        conn.add_down(3);
        let c2 = Collector::new();
        c2.open("local", "a", "b", || {}).add_up(2);
        s.started("t", &c2);
        s.stopped("t", &c); // 迟到的停止不能动新实例。
        s.sample();
        assert_eq!(total(&s, "t"), (8, 10));

        // 停止：最后一段流量立即结算。
        c2.open("local", "a", "b", || {}).add_down(4);
        s.stopped("t", &c2);
        assert_eq!(total(&s, "t"), (8, 14));
        s.sample();
        assert_eq!(total(&s, "t"), (8, 14));

        s.remove("t");
        assert_eq!(total(&s, "t"), (0, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn flush_records_unsampled_tunnels_once() {
        let (s, dir) = service();
        let c = Collector::new();
        let conn = c.open("local", "a", "b", || {});
        s.started("t", &c);
        conn.add_up(9);
        s.flush();
        s.stopped("t", &c);
        s.flush();
        assert_eq!(total(&s, "t"), (9, 0));
        assert!(dir.join("tunnel_traffic.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn idle_samples_clear_graph_and_expire_stale_points() {
        let (s, _) = service();
        let c = Collector::new();
        s.started("t", &c);
        c.open("local", "a", "b", || {}).add_up(7);
        assert_eq!(s.sample().unwrap().up, 7);
        s.stopped("t", &c);
        for _ in 0..HISTORY_SIZE {
            let tr = s.sample().unwrap();
            assert!(tr.tunnels.is_empty());
            assert_eq!((tr.up, tr.down), (0, 0));
        }
        assert!(s.sample().is_none());
        assert!(s.history().iter().all(|p| p.up == 0));
        // 睡眠后没有逐秒的补样，恢复时仍要丢弃窗口外的点。
        for p in &mut s.state.lock().unwrap().history {
            p.t -= 180_000;
        }
        s.started("t", &Collector::new());
        assert!(s.sample().is_some());
        assert_eq!(s.history().len(), 1);
    }
}
