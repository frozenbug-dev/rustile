//! Periodic progress logs for the long phases of a build, with an estimate of the time left.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustile_core::Progress;
use tracing::info;

/// Seconds between progress logs; 0 turns them off.
static INTERVAL_SECS: AtomicU64 = AtomicU64::new(10);

pub(crate) fn set_interval(secs: u64) {
    INTERVAL_SECS.store(secs, Ordering::Relaxed);
}

/// What a phase counts.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Unit {
    Bytes,
    Count,
}

/// Runs `f`, logging how far `progress` is every interval until `f` returns.
pub(crate) fn report<R>(
    phase: &'static str,
    unit: Unit,
    progress: &Progress,
    f: impl FnOnce() -> R,
) -> R {
    let secs = INTERVAL_SECS.load(Ordering::Relaxed);
    if secs == 0 {
        return f();
    }
    let interval = Duration::from_secs(secs);
    let start = Instant::now();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(interval)
            {
                let (done, total) = progress.get();
                let line = describe(done, total, unit, start.elapsed());
                info!(phase, "{line}");
            }
        });
        let result = f();
        drop(stop);
        result
    })
}

/// "41.2% (1.20 / 2.91 GiB), 35.1 MiB/s, about 49s left".
fn describe(done: u64, total: u64, unit: Unit, elapsed: Duration) -> String {
    let amount = |n: u64| match unit {
        Unit::Bytes => format!("{:.2} GiB", n as f64 / f64::from(1 << 30)),
        Unit::Count => format!("{:.1}M", n as f64 / 1e6),
    };
    let secs = elapsed.as_secs_f64();
    let rate = match unit {
        Unit::Bytes => format!("{:.1} MiB/s", done as f64 / f64::from(1 << 20) / secs),
        Unit::Count => format!("{:.0}k/s", done as f64 / 1e3 / secs),
    };
    if total == 0 || done == 0 {
        return format!("{} so far, {rate}", amount(done));
    }
    let fraction = (done as f64 / total as f64).min(1.0);
    let left = secs * (1.0 - fraction) / fraction;
    format!(
        "{:.1}% ({} / {}), {rate}, about {} left",
        fraction * 100.0,
        amount(done),
        amount(total),
        duration(left)
    )
}

/// "1h 02m", "3m 07s", "42s".
fn duration(secs: f64) -> String {
    let s = secs.round() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_progress() {
        let line = describe(1 << 30, 4 << 30, Unit::Bytes, Duration::from_secs(60));
        assert_eq!(
            line,
            "25.0% (1.00 GiB / 4.00 GiB), 17.1 MiB/s, about 3m 00s left"
        );
        let line = describe(500_000, 0, Unit::Count, Duration::from_secs(10));
        assert_eq!(line, "0.5M so far, 50k/s");
        assert_eq!(duration(3725.0), "1h 02m");
    }
}
