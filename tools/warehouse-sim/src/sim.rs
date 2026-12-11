//! What every simulated worker shares: the scaled clock, the HTTP client, the config and the
//! running totals.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveTime, Timelike, Utc};
use common_runtime::site_time::{local_date, local_time};
use rand::RngExt;
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;

use crate::config::{SimConfig, Staff};

pub const DAY: f64 = 86_400.0;

/// Simulated time, on the calendar: day 1 is the date the simulation started, in the site's
/// local time (UK). Real time multiplied by the speed factor, from a start time of day; or, at
/// speed 1 starting "now", the actual time, so everything the services stamp lines up with it
/// (and it follows the clocks going forward and back).
pub struct Clock {
    speed: f64,
    origin: Instant,
    /// When the simulation started, for measuring real time passed in live mode.
    started: chrono::DateTime<Utc>,
    /// Seconds since midnight of day 1 when the simulation started.
    start: f64,
    day1: NaiveDate,
    /// Real time: read the wall clock rather than counting from the start.
    live: bool,
    stop: CancellationToken,
}

impl Clock {
    /// `start`: the time of day to start at, in seconds; `None` for now.
    pub fn new(speed: f64, start: Option<f64>, stop: CancellationToken) -> Self {
        let now = Utc::now();
        Self {
            speed,
            origin: Instant::now(),
            started: now,
            start: start.unwrap_or_else(|| secs_of(local_time(now))),
            day1: local_date(now),
            live: start.is_none() && speed == 1.0,
            stop,
        }
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn live(&self) -> bool {
        self.live
    }

    /// Simulated seconds since the start (midnight) of day 1.
    pub fn now(&self) -> f64 {
        if self.live {
            return self.secs_at(Utc::now());
        }
        self.start + self.origin.elapsed().as_secs_f64() * self.speed
    }

    /// Where a real instant falls on the simulation's calendar, in seconds since day 1 began.
    /// In real time, simply when it happens; faster, it's read as that date and time of day.
    pub fn secs_at(&self, at: chrono::DateTime<Utc>) -> f64 {
        let days = (local_date(at) - self.day1).num_days() as f64;
        days * DAY + secs_of(local_time(at))
    }

    /// Simulated seconds from now until a real instant (negative if it's passed). In real time
    /// that's simply the time between them, which stays right across the clocks changing.
    pub fn until(&self, at: chrono::DateTime<Utc>) -> f64 {
        if self.live {
            return (at - Utc::now()).num_milliseconds() as f64 / 1000.0;
        }
        self.secs_at(at) - self.now()
    }

    /// Simulated seconds since the simulation started, never going backwards: in real time
    /// it's measured on the UTC clock, so the clocks going back in October don't repeat an
    /// hour (which `now()`, being local time, does).
    fn elapsed(&self) -> f64 {
        if self.live {
            return (Utc::now() - self.started).num_milliseconds() as f64 / 1000.0;
        }
        self.origin.elapsed().as_secs_f64() * self.speed
    }

    /// The simulated date today.
    pub fn date(&self) -> NaiveDate {
        self.day1 + chrono::Duration::days((self.now() / DAY).floor() as i64)
    }

    pub fn time_of_day(&self) -> f64 {
        self.now().rem_euclid(DAY)
    }

    pub fn hour(&self) -> usize {
        (self.time_of_day() / 3600.0) as usize % 24
    }

    /// Simulated seconds until the next hour starts.
    pub fn until_next_hour(&self) -> f64 {
        3600.0 - self.time_of_day() % 3600.0
    }

    /// "Wed 9 Dec 06:32".
    pub fn label(&self) -> String {
        let t = self.time_of_day() as u64;
        format!(
            "{} {:02}:{:02}",
            self.date().format("%a %-d %b"),
            t / 3600,
            t % 3600 / 60
        )
    }

    pub fn stopping(&self) -> bool {
        self.stop.is_cancelled()
    }

    pub fn stop_token(&self) -> &CancellationToken {
        &self.stop
    }

    /// Let `sim_secs` of simulated time pass. Returns false if the simulation is stopping.
    ///
    /// Long waits are slept in short steps against the clock, so a computer that goes to sleep
    /// part-way (which pauses timers) catches up when it wakes rather than running late. Time
    /// is measured as time passed, so a wait across the clocks changing is the right length.
    pub async fn wait(&self, sim_secs: f64) -> bool {
        let until = self.elapsed() + sim_secs.max(0.0);
        loop {
            let left = (until - self.elapsed()) / self.speed;
            if left <= 0.0 {
                return !self.stopping();
            }
            let step = Duration::from_secs_f64(left.min(30.0));
            tokio::select! {
                _ = tokio::time::sleep(step) => {}
                _ = self.stop.cancelled() => return false,
            }
        }
    }

    /// Wait a little before looking for work again: half a minute of simulated time, but
    /// between half a second and three real seconds so a slow clock still notices new work and
    /// a fast one doesn't hammer the services.
    pub async fn idle(&self) -> bool {
        let real = (30.0 / self.speed).clamp(0.5, 3.0);
        self.wait(real * self.speed).await
    }
}

/// A task's duration: the configured average, varied by ±30%.
pub fn vary(average: f64) -> f64 {
    average * rand::rng().random_range(0.7..1.3)
}

/// A whole number in `[min, max]`.
pub fn between([min, max]: [u32; 2]) -> u32 {
    rand::rng().random_range(min..=max)
}

/// How a service answered.
pub enum Reply<T> {
    /// 2xx with a body.
    Ok(T),
    /// 204: nothing to do.
    Nothing,
    /// 4xx/5xx, with the error message.
    Refused(StatusCode, String),
    /// Couldn't reach it, or the body wasn't what we expected.
    Failed(String),
}

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
}

impl Api {
    pub fn new() -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
        })
    }

    pub async fn post<T: DeserializeOwned>(&self, url: &str, body: &serde_json::Value) -> Reply<T> {
        Self::reply(self.http.post(url).json(body).send().await).await
    }

    pub async fn get<T: DeserializeOwned>(&self, url: &str) -> Reply<T> {
        Self::reply(self.http.get(url).send().await).await
    }

    async fn reply<T: DeserializeOwned>(
        response: Result<reqwest::Response, reqwest::Error>,
    ) -> Reply<T> {
        match response {
            Ok(r) if r.status() == StatusCode::NO_CONTENT => Reply::Nothing,
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(body) => Reply::Ok(body),
                Err(e) => Reply::Failed(format!("unreadable reply: {e}")),
            },
            Ok(r) => {
                let status = r.status();
                let text = r.text().await.unwrap_or_default();
                let message = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| v["error"].as_str().map(String::from))
                    .unwrap_or(text);
                Reply::Refused(status, message)
            }
            Err(e) => Reply::Failed(e.to_string()),
        }
    }
}

/// Running totals, logged every simulated hour.
#[derive(Default)]
pub struct Stats {
    pub cases_resolved: AtomicU64,
    pub units_restowed: AtomicU64,
    pub units_written_off: AtomicU64,
    pub trucks: AtomicU64,
    pub cases_unloaded: AtomicU64,
    pub cases_received: AtomicU64,
    pub units_received: AtomicU64,
    pub units_damaged: AtomicU64,
    pub totes_stowed: AtomicU64,
    pub units_stowed: AtomicU64,
    pub units_to_problem_solve: AtomicU64,
    pub orders_placed: AtomicU64,
    pub orders_refused: AtomicU64,
    pub picks: AtomicU64,
    pub units_picked: AtomicU64,
    pub short_picks: AtomicU64,
    pub counts: AtomicU64,
    pub orders_packed: AtomicU64,
    pub packages: AtomicU64,
    pub linehaul_arrived: AtomicU64,
    pub routes_planned: AtomicU64,
    pub stops_delivered: AtomicU64,
    pub stops_failed: AtomicU64,
    pub installed: AtomicU64,
    pub recycled: AtomicU64,
}

impl Stats {
    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let g = |c: &AtomicU64| c.load(Ordering::Relaxed);
        serde_json::json!({
            "trucks": g(&self.trucks),
            "cases_unloaded": g(&self.cases_unloaded),
            "cases_received": g(&self.cases_received),
            "units_received": g(&self.units_received),
            "units_damaged": g(&self.units_damaged),
            "totes_stowed": g(&self.totes_stowed),
            "units_stowed": g(&self.units_stowed),
            "units_to_problem_solve": g(&self.units_to_problem_solve),
            "cases_resolved": g(&self.cases_resolved),
            "units_restowed": g(&self.units_restowed),
            "units_written_off": g(&self.units_written_off),
            "orders_placed": g(&self.orders_placed),
            "orders_refused": g(&self.orders_refused),
            "picks": g(&self.picks),
            "units_picked": g(&self.units_picked),
            "short_picks": g(&self.short_picks),
            "counts": g(&self.counts),
            "orders_packed": g(&self.orders_packed),
            "packages": g(&self.packages),
            "linehaul_arrived": g(&self.linehaul_arrived),
            "routes_planned": g(&self.routes_planned),
            "stops_delivered": g(&self.stops_delivered),
            "stops_failed": g(&self.stops_failed),
            "installed": g(&self.installed),
            "recycled": g(&self.recycled),
        })
    }
}

/// The jobs people do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Unloader,
    Receiver,
    Stower,
    Picker,
    Counter,
    Packer,
    ProblemSolver,
}

impl Role {
    pub const ALL: [Role; 7] = [
        Role::Unloader,
        Role::Receiver,
        Role::Stower,
        Role::Picker,
        Role::Counter,
        Role::Packer,
        Role::ProblemSolver,
    ];

    pub fn headcount(self, staff: &Staff) -> u32 {
        match self {
            Role::Unloader => staff.unloaders,
            Role::Receiver => staff.receivers,
            Role::Stower => staff.stowers,
            Role::Picker => staff.pickers,
            Role::Counter => staff.counters,
            Role::Packer => staff.packers,
            Role::ProblemSolver => staff.problem_solvers,
        }
    }

    /// The worker's id as the services see it. Receivers use numeric badges.
    pub fn worker_id(self, n: u32) -> String {
        match self {
            Role::Unloader => format!("UL-{n:02}"),
            Role::Receiver => format!("{}", 2000 + n),
            Role::Stower => format!("ST-{n:02}"),
            Role::Picker => format!("PK-{n:02}"),
            Role::Counter => format!("CT-{n:02}"),
            Role::Packer => format!("PA-{n:02}"),
            Role::ProblemSolver => format!("PS-{n:02}"),
        }
    }
}

pub struct Sim {
    pub config: SimConfig,
    pub clock: Clock,
    pub api: Api,
    pub stats: Stats,
}

pub type Ctx = Arc<Sim>;

impl Sim {
    /// Is worker `n` (from 1) of this role on shift now, and not on a break?
    pub fn on_shift(&self, role: Role, n: u32) -> bool {
        let now = self.clock.time_of_day();
        let Some(shift) = self.config.shift_at(now) else {
            return false;
        };
        n <= role.headcount(&shift.staff) && !self.config.on_break(shift, now, n)
    }

    /// Wait until worker `n` is on shift. Returns false if the simulation is stopping.
    pub async fn clock_in(&self, role: Role, n: u32) -> bool {
        while !self.on_shift(role, n) {
            if !self.clock.wait(60.0).await {
                return false;
            }
        }
        !self.clock.stopping()
    }
}

/// Log a refusal or failure and pause before trying again. Returns false if stopping.
pub async fn setback<T>(ctx: &Sim, who: &str, what: &str, reply: Reply<T>) -> bool {
    match reply {
        Reply::Refused(status, message) => {
            tracing::warn!(who, %status, "{what}: {message}")
        }
        Reply::Failed(message) => tracing::warn!(who, "{what}: {message}"),
        Reply::Ok(_) | Reply::Nothing => {}
    }
    ctx.clock.idle().await
}

/// Seconds since midnight for a time of day.
fn secs_of(t: NaiveTime) -> f64 {
    f64::from(t.num_seconds_from_midnight()) + f64::from(t.nanosecond()) / 1e9
}
