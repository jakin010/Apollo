use super::writer::number;
use super::{CounterVec, Histogram, Writer};

#[test]
fn histograms_render_cumulative_buckets() {
    let h = Histogram::new(&[1.0, 2.0]);
    for v in [0.5, 1.5, 1.7, 9.0] {
        h.observe(v);
    }
    let mut w = Writer::default();
    w.histogram("x_seconds", "X.", &[("m\"1", &h)]);
    let text = w.0;
    assert!(text.contains("# TYPE x_seconds histogram"), "{text}");
    assert!(
        text.contains("x_seconds_bucket{model=\"m\\\"1\",le=\"1\"} 1"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_bucket{model=\"m\\\"1\",le=\"2\"} 3"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_bucket{model=\"m\\\"1\",le=\"+Inf\"} 4"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_sum{model=\"m\\\"1\"} 12.7"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_count{model=\"m\\\"1\"} 4"),
        "{text}"
    );
}

#[test]
fn numbers_and_counters() {
    assert_eq!(number(3.0), "3");
    assert_eq!(number(0.25), "0.25");
    assert_eq!(number(f64::INFINITY), "+Inf");
    let c = CounterVec::default();
    c.inc(&["finished", "ok"]);
    c.inc(&["finished", "ok"]);
    c.inc(&["progress", "error"]);
    let mut w = Writer::default();
    w.counter_vec("d_total", "D.", &["event", "result"], &c);
    assert!(
        w.0.contains("d_total{event=\"finished\",result=\"ok\"} 2"),
        "{}",
        w.0
    );
    assert!(
        w.0.contains("d_total{event=\"progress\",result=\"error\"} 1"),
        "{}",
        w.0
    );
}
