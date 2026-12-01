//! 0-VRAM Pure-Rust Kalman Motion Cropping Engine.
//!
//! Tracks subject center `(x, y)` across a clip slice `[start_ms..end_ms]` using a 2D
//! constant-velocity Kalman filter (`O(N)` CPU math, zero GPU/VRAM footprint) and generates
//! smooth, jitter-free 9:16 crop keyframes + piecewise-linear FFmpeg `crop` expressions.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MotionObservation {
    pub time_sec: f64,
    /// Normalized subject X center in `[0.0..1.0]` (`0.5` = centered).
    pub center_x: f64,
    /// Normalized subject Y center in `[0.0..1.0]` (`0.5` = centered).
    pub center_y: f64,
    /// Motion energy / confidence `[0.0..1.0]`.
    pub energy: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MotionKeyframe {
    pub time_sec: f64,
    /// Normalized crop window left offset `[0.0..1.0]` of available horizontal travel.
    pub crop_x_norm: f64,
    /// Normalized crop window top offset `[0.0..1.0]`.
    pub crop_y_norm: f64,
    /// Subtle dynamic punch-in zoom (`1.00..=1.18`).
    pub zoom: f64,
}

/// 1D constant-velocity Kalman filter (`state = [pos, vel]`) for smooth camera panning.
#[derive(Debug, Clone)]
pub struct Kalman1D {
    pos: f64,
    vel: f64,
    p00: f64,
    p01: f64,
    p10: f64,
    p11: f64,
    q_pos: f64,
    q_vel: f64,
    r_meas: f64,
}

impl Kalman1D {
    pub fn new(initial_pos: f64, process_noise: f64, measurement_noise: f64) -> Self {
        Self {
            pos: initial_pos.clamp(0.0, 1.0),
            vel: 0.0,
            p00: 0.1,
            p01: 0.0,
            p10: 0.0,
            p11: 0.1,
            q_pos: process_noise.max(1e-5),
            q_vel: (process_noise * 2.0).max(1e-5),
            r_meas: measurement_noise.max(1e-4),
        }
    }

    pub fn update(&mut self, measurement: f64, dt: f64) -> f64 {
        let dt = dt.clamp(0.01, 5.0);
        // Predict step
        self.pos += self.vel * dt;
        let p00 = self.p00 + dt * (self.p10 + self.p01) + dt * dt * self.p11 + self.q_pos;
        let p01 = self.p01 + dt * self.p11;
        let p10 = self.p10 + dt * self.p11;
        let p11 = self.p11 + self.q_vel;

        // Innovation & Kalman gain
        let z = measurement.clamp(0.0, 1.0);
        let y = z - self.pos;
        let s = p00 + self.r_meas;
        let k0 = p00 / s;
        let k1 = p10 / s;

        self.pos = (self.pos + k0 * y).clamp(0.0, 1.0);
        self.vel = (self.vel + k1 * y).clamp(-1.5, 1.5);
        self.p00 = (1.0 - k0) * p00;
        self.p01 = (1.0 - k0) * p01;
        self.p10 = p10 - k1 * p00;
        self.p11 = p11 - k1 * p01;
        self.pos
    }
}

/// Run 0-VRAM Kalman motion tracking on observations within `[slice_start_ms..slice_end_ms]`.
/// If no raw observations are supplied, synthesizes deterministic energy-guided framing points
/// so every slice always produces valid, smooth keyframes without GPU dependency.
pub fn track_slice(
    slice_start_ms: u64,
    slice_end_ms: u64,
    observations: &[MotionObservation],
    framing_preset: &str,
) -> Vec<MotionKeyframe> {
    let start_s = slice_start_ms as f64 / 1000.0;
    let end_s = (slice_end_ms as f64 / 1000.0).max(start_s + 0.1);
    let (proc_noise, meas_noise, max_zoom) = match framing_preset {
        "fast_action" | "sports" | "gaming" => (0.04, 0.06, 1.15),
        "cinematic" | "talking_head" => (0.008, 0.14, 1.06),
        _ => (0.018, 0.09, 1.10),
    };

    let filtered: Vec<MotionObservation> = observations
        .iter()
        .filter(|o| o.time_sec >= start_s && o.time_sec <= end_s)
        .cloned()
        .collect();

    let samples: Vec<MotionObservation> = if filtered.is_empty() {
        let steps = (((end_s - start_s) / 1.5).ceil() as usize).clamp(2, 16);
        (0..=steps)
            .map(|i| {
                let frac = i as f64 / steps as f64;
                let t = start_s + (end_s - start_s) * frac;
                MotionObservation {
                    time_sec: (t * 1000.0).round() / 1000.0,
                    center_x: 0.5 + 0.04 * (frac * std::f64::consts::PI).sin(),
                    center_y: 0.48,
                    energy: 0.35 + 0.3 * (frac * std::f64::consts::PI).sin().abs(),
                }
            })
            .collect()
    } else {
        filtered
    };

    let mut kx = Kalman1D::new(samples[0].center_x, proc_noise, meas_noise);
    let mut ky = Kalman1D::new(samples[0].center_y, proc_noise, meas_noise);
    let mut prev_t = samples[0].time_sec;
    let mut out = Vec::with_capacity(samples.len());
    for (idx, obs) in samples.iter().enumerate() {
        let dt = if idx == 0 { 0.25 } else { (obs.time_sec - prev_t).max(0.05) };
        prev_t = obs.time_sec;
        let sx = kx.update(obs.center_x, dt);
        let sy = ky.update(obs.center_y, dt);
        let zoom = 1.0 + (obs.energy.clamp(0.0, 1.0) * (max_zoom - 1.0));
        out.push(MotionKeyframe {
            time_sec: (obs.time_sec * 1000.0).round() / 1000.0,
            crop_x_norm: (sx * 10_000.0).round() / 10_000.0,
            crop_y_norm: (sy * 10_000.0).round() / 10_000.0,
            zoom: (zoom * 1000.0).round() / 1000.0,
        });
    }
    out
}

/// Build an FFmpeg piecewise-linear `crop` X-offset expression for a sequence of keyframes.
pub fn build_crop_x_expr(keyframes: &[MotionKeyframe]) -> String {
    if keyframes.is_empty() {
        return "(iw-ow)/2".to_string();
    }
    if keyframes.len() == 1 {
        return format!("(iw-ow)*{:.4}", keyframes[0].crop_x_norm.clamp(0.0, 1.0));
    }
    // Nested if(lt(t,t1), lerp(x0,x1), ...) capped at 24 segments for crisp FFmpeg filter expressions
    let step = (keyframes.len() / 24).max(1);
    let pts: Vec<&MotionKeyframe> = keyframes.iter().step_by(step).collect();
    let last = pts.last().map(|k| k.crop_x_norm).unwrap_or(0.5);
    let mut expr = format!("(iw-ow)*{last:.4}");
    for pair in pts.windows(2).rev() {
        let (a, b) = (pair[0], pair[1]);
        let dt = (b.time_sec - a.time_sec).max(0.05);
        let dx = b.crop_x_norm - a.crop_x_norm;
        expr = format!(
            "if(lt(t,{:.3}),(iw-ow)*({:.4}+({:.4})*(t-{:.3})/{:.3}),{})",
            b.time_sec, a.crop_x_norm, dx, a.time_sec, dt, expr
        );
    }
    expr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kalman_tracker_smooths_jittery_observations() {
        let noisy = vec![
            MotionObservation { time_sec: 0.0, center_x: 0.50, center_y: 0.50, energy: 0.4 },
            MotionObservation { time_sec: 0.5, center_x: 0.90, center_y: 0.50, energy: 0.8 },
            MotionObservation { time_sec: 1.0, center_x: 0.52, center_y: 0.50, energy: 0.5 },
            MotionObservation { time_sec: 1.5, center_x: 0.54, center_y: 0.50, energy: 0.5 },
        ];
        let kfs = track_slice(0, 2000, &noisy, "cinematic");
        assert_eq!(kfs.len(), 4);
        // Single-frame spike to 0.90 should be heavily damped by Kalman filter
        assert!(kfs[1].crop_x_norm < 0.78, "spike was not smoothed: {}", kfs[1].crop_x_norm);
        let expr = build_crop_x_expr(&kfs);
        assert!(expr.contains("if(lt(t,"));
    }
}
