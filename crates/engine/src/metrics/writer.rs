use std::fmt::Write as _;

use super::{CounterVec, Histogram};

/// Builds the exposition text.
#[derive(Default)]
pub(crate) struct Writer(pub(crate) String);

impl Writer {
    pub(crate) fn family(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}");
        let _ = writeln!(self.0, "# TYPE {name} {kind}");
    }

    pub(crate) fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.0.push_str(name);
        if !labels.is_empty() {
            self.0.push('{');
            for (i, (k, v)) in labels.iter().enumerate() {
                if i > 0 {
                    self.0.push(',');
                }
                let _ = write!(self.0, "{k}=\"{}\"", escape(v));
            }
            self.0.push('}');
        }
        let _ = writeln!(self.0, " {}", number(value));
    }

    pub(crate) fn gauge(&mut self, name: &str, help: &str, value: f64) {
        self.family(name, "gauge", help);
        self.sample(name, &[], value);
    }

    pub(crate) fn counter(&mut self, name: &str, help: &str, value: u64) {
        self.family(name, "counter", help);
        self.sample(name, &[], value as f64);
    }

    pub(crate) fn counter_vec(
        &mut self, name: &str, help: &str, keys: &[&str], values: &CounterVec,
    ) {
        self.family(name, "counter", help);
        for (labels, n) in values.snapshot() {
            let pairs: Vec<(&str, &str)> = keys.iter().copied().zip(labels).collect();
            self.sample(name, &pairs, n as f64);
        }
    }

    /// One histogram family; each entry is (model label value, or "" for
    /// none, histogram).
    pub(crate) fn histogram(&mut self, name: &str, help: &str, entries: &[(&str, &Histogram)]) {
        self.family(name, "histogram", help);
        for (model, h) in entries {
            let s = h.snapshot();
            let base: Vec<(&str, &str)> = if model.is_empty() {
                Vec::new()
            } else {
                vec![("model", model)]
            };
            let mut cumulative = 0;
            for (bound, n) in h.bounds.iter().zip(&s.counts) {
                cumulative += n;
                let le = number(*bound);
                let mut labels = base.clone();
                labels.push(("le", &le));
                self.sample(&format!("{name}_bucket"), &labels, cumulative as f64);
            }
            let mut labels = base.clone();
            labels.push(("le", "+Inf"));
            self.sample(&format!("{name}_bucket"), &labels, s.count as f64);
            self.sample(&format!("{name}_sum"), &base, s.sum);
            self.sample(&format!("{name}_count"), &base, s.count as f64);
        }
    }
}

/// A sample value: integers without a fraction, `+Inf`/`-Inf`/`NaN` as
/// Prometheus spells them.
pub(super) fn number(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "+Inf" } else { "-Inf" }.into()
    } else if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Escape a label value: backslash, double quote and newline.
fn escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
