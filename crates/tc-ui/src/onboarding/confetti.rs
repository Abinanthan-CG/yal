//! Deterministic confetti celebration burst physics for the Ready step.

use crate::theme::Color;

/// Deterministic particle count spawned on Step 5 full-canvas confetti celebration.
pub const CONFETTI_PARTICLE_COUNT: usize = 140;
/// Full animated confetti celebration duration in seconds.
pub const CONFETTI_DURATION_SECS: f32 = 1.35;
/// Reduced-motion static celebration duration in seconds (`animations_enabled == false`).
pub const REDUCED_MOTION_DURATION_SECS: f32 = 0.60;
/// Maximum physics step delta-time in seconds.
pub const CONFETTI_MAX_DT_SECS: f32 = 0.05;

// ============================================================================
// Deterministic Direct2D Confetti Particle Engine (`ConfettiBurst`)
// ============================================================================

/// Vibrant 6-color YAL celebration palette (`#5E9EFF`, `#FF6B6B`, `#F59E0B`,
/// `#10B981`, `#A78BFA`, `#38BDF8`).
pub const CONFETTI_COLORS: [Color; 6] = [
    Color::rgb(0x5E, 0x9E, 0xFF),
    Color::rgb(0xFF, 0x6B, 0x6B),
    Color::rgb(0xF5, 0x9E, 0x0B),
    Color::rgb(0x10, 0xB9, 0x81),
    Color::rgb(0xA7, 0x8B, 0xFA),
    Color::rgb(0x38, 0xBD, 0xF8),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfettiParticle {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub angle: f32,
    pub angular_vel: f32,
    pub width: f32,
    pub height: f32,
    pub color: Color,
    pub alpha: f32,
    pub is_circle: bool,
}

#[derive(Debug, Clone)]
pub struct ConfettiBurst {
    pub particles: Vec<ConfettiParticle>,
    pub elapsed: f32,
    pub duration: f32,
    pub animations_enabled: bool,
}

struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as u32 as f32) / ((1u32 << 24) as f32)
    }

    fn range(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }
}

impl ConfettiBurst {
    pub fn new(animations_enabled: bool) -> Self {
        Self::with_seed(0x5941_4C5F_434F_4E46, animations_enabled)
    }

    pub fn with_seed(seed: u64, animations_enabled: bool) -> Self {
        if !animations_enabled {
            return Self {
                particles: Vec::new(),
                elapsed: 0.0,
                duration: REDUCED_MOTION_DURATION_SECS,
                animations_enabled: false,
            };
        }

        let mut rng = XorShift64::new(seed);
        let mut particles = Vec::with_capacity(CONFETTI_PARTICLE_COUNT);

        for i in 0..CONFETTI_PARTICLE_COUNT {
            let left_cannon = i % 2 == 0;
            let origin_x = if left_cannon {
                260.0 + rng.range(-48.0, 48.0)
            } else {
                780.0 + rng.range(-48.0, 48.0)
            };
            let origin_y = 370.0 + rng.range(-28.0, 28.0);

            let launch_deg = if left_cannon {
                rng.range(-108.0, -28.0)
            } else {
                rng.range(-152.0, -72.0)
            };
            let launch_rad = launch_deg.to_radians();
            let speed = rng.range(320.0, 820.0);

            let vx = speed * launch_rad.cos();
            let vy = speed * launch_rad.sin();
            let angle = rng.range(0.0, std::f32::consts::TAU);
            let angular_vel = rng.range(-9.5, 9.5);
            let is_circle = (i % 4) == 0;
            let width = if is_circle {
                rng.range(5.5, 8.5)
            } else {
                rng.range(7.5, 12.5)
            };
            let height = if is_circle {
                width
            } else {
                rng.range(4.0, 7.0)
            };
            let color = CONFETTI_COLORS[i % CONFETTI_COLORS.len()];

            particles.push(ConfettiParticle {
                x: origin_x,
                y: origin_y,
                vx,
                vy,
                angle,
                angular_vel,
                width,
                height,
                color,
                alpha: 1.0,
                is_circle,
            });
        }

        Self {
            particles,
            elapsed: 0.0,
            duration: CONFETTI_DURATION_SECS,
            animations_enabled: true,
        }
    }

    /// Advances confetti physics by `raw_dt` seconds (clamped to `[0.0, 0.05]`).
    /// Returns `true` when the celebration has completed its duration.
    pub fn step(&mut self, raw_dt: f32) -> bool {
        let dt = if raw_dt.is_finite() {
            raw_dt.clamp(0.0, CONFETTI_MAX_DT_SECS)
        } else {
            0.0
        };
        self.elapsed += dt;

        if self.animations_enabled && dt > 0.0 {
            let gravity = 760.0_f32;
            let drag_factor = (1.0 - 1.75 * dt).clamp(0.0, 1.0);
            let progress = (self.elapsed / self.duration.max(0.001)).clamp(0.0, 1.0);
            let fade = if progress < 0.58 {
                1.0
            } else {
                (1.0 - (progress - 0.58) / 0.42).clamp(0.0, 1.0)
            };

            for p in &mut self.particles {
                p.vx *= drag_factor;
                p.vy = p.vy * drag_factor + gravity * dt;
                p.x += p.vx * dt;
                p.y += p.vy * dt;
                p.angle += p.angular_vel * dt;
                p.alpha = fade;
            }
        }

        self.is_finished()
    }

    pub fn is_finished(&self) -> bool {
        self.elapsed >= self.duration
    }

    /// Opacity `[0.0..=1.0]` for the `"You're all set!"` celebratory checkmark badge,
    /// which fades in smoothly after `0.30 s` (or immediately when reduced motion is active).
    pub fn badge_opacity(&self) -> f32 {
        if !self.animations_enabled {
            1.0
        } else if self.elapsed <= 0.30 {
            0.0
        } else {
            ((self.elapsed - 0.30) / 0.22).clamp(0.0, 1.0)
        }
    }
}
