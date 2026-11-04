//! Run statistics and formatting.

use serde::Serialize;

pub fn human_bytes(n: u64) -> String {
    let mut value = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{} B", n)
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} TiB")
}

pub fn human_duration(seconds: f64) -> String {
    if seconds < 1.0 {
        format!("{:.0} ms", seconds * 1000.0)
    } else if seconds < 60.0 {
        format!("{seconds:.2} s")
    } else {
        let minutes = (seconds / 60.0).floor();
        let secs = seconds % 60.0;
        if minutes < 60.0 {
            format!("{}m {secs:04.1}s", minutes as u64)
        } else {
            let hours = (minutes / 60.0).floor();
            let mins = minutes % 60.0;
            format!("{}h {mins:02.0}m {secs:04.1}s", hours as u64)
        }
    }
}

pub fn human_rate(bytes_per_second: f64) -> String {
    format!("{}/s", human_bytes(bytes_per_second.max(0.0) as u64))
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RunStats {
    pub mode: String,
    pub input_path: String,
    pub output_path: String,
    pub input_codec: String,
    pub output_codec: String,
    pub level: Option<i32>,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub payload_bytes: u64,
    pub entries: u64,
    pub chunks: u64,
    pub duration_s: f64,
    pub pool_peak_bytes: u64,
    pub pool_capacity_bytes: u64,
    pub buffer_size: usize,
    pub peak_in_use_buffers: usize,
    pub max_buffers: usize,
    pub dry_run: bool,
    pub verified: Option<bool>,
    pub skipped_entries: u64,
    pub crc32: Option<u32>,
    pub note: String,
}

impl RunStats {
    pub fn intermediate_bytes_avoided(&self) -> u64 {
        self.payload_bytes
    }

    pub fn naive_disk_write_bytes(&self) -> u64 {
        self.payload_bytes.saturating_add(self.output_bytes)
    }

    pub fn actual_disk_write_bytes(&self) -> u64 {
        if self.dry_run {
            0
        } else {
            self.output_bytes
        }
    }

    pub fn write_saved_bytes(&self) -> u64 {
        self.naive_disk_write_bytes()
            .saturating_sub(self.actual_disk_write_bytes())
    }

    pub fn output_ratio(&self) -> f64 {
        if self.input_bytes == 0 {
            0.0
        } else {
            self.output_bytes as f64 / self.input_bytes as f64
        }
    }

    pub fn payload_rate(&self) -> f64 {
        if self.duration_s <= 0.0 {
            0.0
        } else {
            self.payload_bytes as f64 / self.duration_s
        }
    }

    /// Merge a few derived fields into the serialized JSON representation.
    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        if let Some(obj) = value.as_object_mut() {
            obj.insert(
                "intermediate_bytes_avoided".into(),
                self.intermediate_bytes_avoided().into(),
            );
            obj.insert(
                "naive_disk_write_bytes".into(),
                self.naive_disk_write_bytes().into(),
            );
            obj.insert(
                "actual_disk_write_bytes".into(),
                self.actual_disk_write_bytes().into(),
            );
            obj.insert("write_saved_bytes".into(), self.write_saved_bytes().into());
            obj.insert(
                "output_ratio".into(),
                serde_json::Number::from_f64(self.output_ratio())
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
            );
            obj.insert(
                "payload_rate".into(),
                serde_json::Number::from_f64(self.payload_rate())
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        value
    }

    pub fn summary(&self) -> String {
        let title = if self.dry_run {
            "SEC dry-run"
        } else {
            "SEC recompress"
        };
        let mut out_codec = self.output_codec.clone();
        if let Some(level) = self.level {
            if self.output_codec != "store" {
                out_codec = format!("{} level {}", self.output_codec, level);
            }
        }

        let mut rows: Vec<(&str, String)> = vec![
            (
                "input",
                format!("{}  {}", human_bytes(self.input_bytes), self.input_codec),
            ),
            (
                "output",
                format!(
                    "{}  {}  ({:.1}% of input)",
                    human_bytes(self.output_bytes),
                    out_codec,
                    self.output_ratio() * 100.0
                ),
            ),
            (
                "payload",
                format!(
                    "{} moved through {} RAM pool (peak {})",
                    human_bytes(self.payload_bytes),
                    human_bytes(self.pool_capacity_bytes),
                    human_bytes(self.pool_peak_bytes)
                ),
            ),
            (
                "avoided",
                format!(
                    "{} of intermediate disk writes",
                    human_bytes(self.intermediate_bytes_avoided())
                ),
            ),
            (
                "disk",
                format!(
                    "{} written vs {} naive",
                    human_bytes(self.actual_disk_write_bytes()),
                    human_bytes(self.naive_disk_write_bytes())
                ),
            ),
            (
                "speed",
                format!(
                    "{} payload in {}",
                    human_rate(self.payload_rate()),
                    human_duration(self.duration_s)
                ),
            ),
        ];
        if self.mode == "zip" {
            rows.push((
                "entries",
                format!("{}  ({} skipped)", self.entries, self.skipped_entries),
            ));
        }
        if let Some(ok) = self.verified {
            rows.push(("verify", if ok { "ok" } else { "FAILED" }.to_string()));
        }
        if !self.note.is_empty() {
            rows.push(("note", self.note.clone()));
        }

        let width = rows.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
        let mut lines = vec![
            title.to_string(),
            format!("  {} -> {}", self.input_path, self.output_path),
            String::new(),
        ];
        for (key, value) in rows {
            lines.push(format!("  {key:<width$}  {value}"));
        }
        lines.join("\n")
    }
}
