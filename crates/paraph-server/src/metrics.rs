use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use crate::mcp::TOOLS;

const METHODS: [&str; 8] = [
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "OTHER",
];
const WAL_BUCKET_MS: [u64; 9] = [1, 5, 10, 25, 50, 100, 250, 500, 1000];
const OUTCOMES: [&str; 2] = ["ok", "error"];

#[derive(Default)]
pub(crate) struct Metrics {
    pub deliveries: [AtomicU64; 2],
    pub rooms: AtomicU64,
    pub peers: AtomicU64,
    pub connections: AtomicU64,
    pub violations: AtomicU64,
    http: [[AtomicU64; 4]; METHODS.len()],
    wal_buckets: [AtomicU64; WAL_BUCKET_MS.len() + 1],
    wal_ns: AtomicU64,
    wal_errors: AtomicU64,
    pub compactions: [AtomicU64; 2],
    pub mcp_requests: [AtomicU64; 2],
    tools: [[AtomicU64; 2]; TOOLS.len() + 1],
}

pub(crate) struct Active<'a>(&'a AtomicU64);

impl<'a> Active<'a> {
    pub fn new(gauge: &'a AtomicU64) -> Self {
        gauge.fetch_add(1, Relaxed);
        Self(gauge)
    }
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

impl Metrics {
    pub fn record_http(&self, method: &str, status: u16) {
        let class = status / 100;
        if (2..=5).contains(&class) {
            let index = METHODS
                .iter()
                .position(|m| *m == method)
                .unwrap_or(METHODS.len() - 1);
            self.http[index][usize::from(class - 2)].fetch_add(1, Relaxed);
        }
    }

    pub fn record_flush(&self, elapsed: Duration, failed: bool) {
        let bucket = WAL_BUCKET_MS.partition_point(|&ms| Duration::from_millis(ms) < elapsed);
        self.wal_buckets[bucket].fetch_add(1, Relaxed);
        self.wal_ns.fetch_add(elapsed.as_nanos() as u64, Relaxed);
        if failed {
            self.wal_errors.fetch_add(1, Relaxed);
        }
    }

    pub fn record_tool(&self, name: &str, failed: bool) {
        let index = TOOLS
            .iter()
            .position(|t| t.0 == name)
            .unwrap_or(TOOLS.len());
        self.tools[index][usize::from(failed)].fetch_add(1, Relaxed);
    }

    pub fn render(&self, backend: &str) -> String {
        let mut out = String::new();
        writeln!(out, "# TYPE paraph_build_info gauge\nparaph_build_info{{version=\"{}\",db_backend=\"{backend}\"}} 1", env!("CARGO_PKG_VERSION")).unwrap();
        for (name, kind, value) in [
            ("active_rooms", "gauge", &self.rooms),
            ("active_ws_connections", "gauge", &self.peers),
            ("ws_connections_total", "counter", &self.connections),
            ("ws_auth_violations_total", "counter", &self.violations),
            ("wal_flush_errors_total", "counter", &self.wal_errors),
        ] {
            writeln!(
                out,
                "# TYPE paraph_{name} {kind}\nparaph_{name} {}",
                value.load(Relaxed)
            )
            .unwrap();
        }
        out.push_str("# TYPE paraph_webhook_deliveries_total counter\n");
        for (label, count) in OUTCOMES.iter().zip(&self.deliveries) {
            writeln!(
                out,
                "paraph_webhook_deliveries_total{{outcome=\"{label}\"}} {}",
                count.load(Relaxed)
            )
            .unwrap();
        }
        out.push_str("# TYPE paraph_http_requests_total counter\n");
        for (method, counts) in METHODS.iter().zip(&self.http) {
            for (i, count) in counts.iter().enumerate() {
                writeln!(
                    out,
                    "paraph_http_requests_total{{method=\"{method}\",status_class=\"{}xx\"}} {}",
                    i + 2,
                    count.load(Relaxed)
                )
                .unwrap();
            }
        }
        let name = "paraph_wal_flush_duration_seconds";
        writeln!(out, "# TYPE {name} histogram").unwrap();
        let mut total = 0;
        for (ms, bucket) in WAL_BUCKET_MS.iter().zip(&self.wal_buckets) {
            total += bucket.load(Relaxed);
            let seconds = *ms as f64 / 1000.0;
            writeln!(out, "{name}_bucket{{le=\"{seconds:?}\"}} {total}").unwrap();
        }
        total += self.wal_buckets[WAL_BUCKET_MS.len()].load(Relaxed);
        writeln!(
            out,
            "{name}_bucket{{le=\"+Inf\"}} {total}\n{name}_count {total}\n{name}_sum {}",
            self.wal_ns.load(Relaxed) as f64 / 1e9
        )
        .unwrap();
        writeln!(
            out,
            "# TYPE paraph_wal_flushes_total counter\nparaph_wal_flushes_total {total}"
        )
        .unwrap();
        out.push_str("# TYPE paraph_compactions_total counter\n");
        for (kind, count) in ["rolling", "shallow"].iter().zip(&self.compactions) {
            writeln!(
                out,
                "paraph_compactions_total{{kind=\"{kind}\"}} {}",
                count.load(Relaxed)
            )
            .unwrap();
        }
        out.push_str("# TYPE paraph_mcp_requests_total counter\n");
        for (outcome, count) in OUTCOMES.iter().zip(&self.mcp_requests) {
            writeln!(
                out,
                "paraph_mcp_requests_total{{outcome=\"{outcome}\"}} {}",
                count.load(Relaxed)
            )
            .unwrap();
        }
        out.push_str("# TYPE paraph_mcp_tool_calls_total counter\n");
        for (tool, counts) in TOOLS
            .iter()
            .map(|t| t.0)
            .chain(["unknown"])
            .zip(&self.tools)
        {
            for (outcome, count) in OUTCOMES.iter().zip(counts) {
                writeln!(
                    out,
                    "paraph_mcp_tool_calls_total{{tool=\"{tool}\",outcome=\"{outcome}\"}} {}",
                    count.load(Relaxed)
                )
                .unwrap();
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_counts_inclusive_buckets_and_groups_unknown_labels() {
        let metrics = Metrics::default();
        metrics.record_flush(Duration::from_millis(5), false);
        metrics.record_flush(Duration::from_millis(1500), true);
        for name in ["made-up", "another"] {
            metrics.record_http(name, 418);
            metrics.record_tool(name, true);
        }
        let scrape = metrics.render("sqlite");
        for line in [
            "paraph_wal_flush_duration_seconds_bucket{le=\"0.001\"} 0",
            "paraph_wal_flush_duration_seconds_bucket{le=\"0.005\"} 1",
            "paraph_wal_flush_duration_seconds_bucket{le=\"1.0\"} 1",
            "paraph_wal_flush_duration_seconds_bucket{le=\"+Inf\"} 2",
            "paraph_wal_flush_duration_seconds_sum 1.505",
            "paraph_wal_flush_duration_seconds_count 2",
            "paraph_wal_flush_errors_total 1",
            "paraph_http_requests_total{method=\"OTHER\",status_class=\"4xx\"} 2",
            "paraph_mcp_tool_calls_total{tool=\"unknown\",outcome=\"error\"} 2",
        ] {
            assert!(scrape.lines().any(|l| l == line), "{line}");
        }
        assert!(!scrape.contains("made-up"));
        assert!(!scrape.contains("another"));
    }
}
