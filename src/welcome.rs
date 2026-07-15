use crossterm::event::KeyEvent;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
    widgets::Widget,
};

use crate::buffered_file::BufferedFileView;
use crate::config::{AppAction, KeyBindings, Theme};
use crate::ui::{AppContext, Component};

struct SimpleRng {
    state: u64,
}

impl SimpleRng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }
    fn next(&mut self) -> u32 {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.state >> 32) as u32
    }
    fn next_range(&mut self, min: u32, max: u32) -> u32 {
        if min >= max {
            return min;
        }
        min + (self.next() % (max - min))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ParticleType {
    Rain,
    Splash { vx: f32, vy: f32 },
    Flow { slide_dir: i8 },
}

struct WaterParticle {
    x: f32,
    y: f32,
    p_type: ParticleType,
    symbol: char,
}

pub struct HydrologyAnimation {
    particles: Vec<WaterParticle>,
    pub pool_heights: Vec<f32>,
    pool_velocities: Vec<f32>,
    width: u16,
    height: u16,
    tick: u64,
    rng: SimpleRng,
}

impl HydrologyAnimation {
    pub fn new(width: u16, height: u16) -> Self {
        let mut hydro = Self {
            particles: Vec::new(),
            pool_heights: vec![0.0f32; width as usize],
            pool_velocities: vec![0.0f32; width as usize],
            width: 0,
            height: 0,
            tick: 0,
            rng: SimpleRng::new(1337),
        };
        hydro.resize(width, height);
        hydro
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        if self.width == width && self.height == height {
            return;
        }
        self.width = width;
        self.height = height;
        self.particles.clear();
        self.pool_heights.resize(width as usize, 0.0);
        self.pool_velocities.resize(width as usize, 0.0);
    }

    fn is_logo_pixel(x: i32, y: i32, start_x: i32, start_y: i32) -> bool {
        let logo_col = x - start_x;
        let logo_row = y - start_y;
        if logo_col >= 0
            && (logo_col as usize) < crate::logo_data::LOGO_WIDTH
            && logo_row >= 0
            && (logo_row as usize) < crate::logo_data::LOGO_HEIGHT
        {
            let cell = crate::logo_data::LOGO_CELLS[logo_row as usize][logo_col as usize];
            cell.fg.is_some() || cell.bg.is_some()
        } else {
            false
        }
    }

    fn rand_hex_char(rng: &mut SimpleRng) -> char {
        let val = rng.next_range(0, 16);
        if val < 10 {
            (b'0' + val as u8) as char
        } else {
            (b'A' + (val - 10) as u8) as char
        }
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        let height_val = self.height;

        if height_val == 0 || self.width == 0 {
            return;
        }

        // 2. Wave-coupled water pool spring simulation
        let damping = 0.95f32;
        let tension = 0.12f32;
        let mut accelerations = vec![0.0f32; self.width as usize];
        for x in 0..self.width as usize {
            let left = if x > 0 {
                self.pool_heights[x - 1]
            } else {
                self.pool_heights[x]
            };
            let right = if x < (self.width as usize - 1) {
                self.pool_heights[x + 1]
            } else {
                self.pool_heights[x]
            };
            let force = left + right - 2.0 * self.pool_heights[x];
            accelerations[x] = force * tension;
        }
        for x in 0..self.width as usize {
            self.pool_velocities[x] = (self.pool_velocities[x] + accelerations[x]) * damping;
            self.pool_heights[x] =
                (self.pool_heights[x] + self.pool_velocities[x] - 0.012).max(0.0);
        }

        // 3. Update active droplets & splashes
        let start_x = (self.width as i32 - crate::logo_data::LOGO_WIDTH as i32) / 2;
        let start_y = (self.height as i32 - crate::logo_data::LOGO_HEIGHT as i32) / 2;

        let mut next_particles = Vec::new();

        // Spawn new raindrops as dynamic hexadecimal data blocks
        let spawn_chance = (self.width as u32 / 12).max(1);
        for _ in 0..self.rng.next_range(1, spawn_chance) {
            let rx = self.rng.next_range(0, self.width as u32) as f32;
            next_particles.push(WaterParticle {
                x: rx,
                y: 0.0,
                p_type: ParticleType::Rain,
                symbol: Self::rand_hex_char(&mut self.rng),
            });
        }

        for mut p in self.particles.drain(..) {
            let px = p.x as i32;
            let py = p.y as i32;

            if px < 0 || px >= self.width as i32 {
                continue;
            }

            let pool_level = self.pool_heights[px as usize];
            let floor_y = self.height as i32 - 1 - (pool_level as i32);

            // Reached bottom water pool boundary -> absorbed!
            if py >= floor_y || py >= self.height as i32 - 1 {
                let splash_force = match p.p_type {
                    ParticleType::Rain => 0.06f32,
                    ParticleType::Splash { vy, .. } => (vy.abs() * 0.02).min(0.04),
                    _ => 0.03f32,
                };
                self.pool_heights[px as usize] =
                    (self.pool_heights[px as usize] + splash_force).min(2.2);

                // Propagate ripples horizontally
                if px > 0 {
                    self.pool_velocities[px as usize - 1] += splash_force * 0.5;
                }
                if px < self.width as i32 - 1 {
                    self.pool_velocities[px as usize + 1] += splash_force * 0.5;
                }
                continue;
            }

            // Periodically cycle active code blocks to make streams flicker elegantly
            if self.tick % 4 == 0
                && (p.p_type == ParticleType::Rain || matches!(p.p_type, ParticleType::Flow { .. }))
            {
                p.symbol = Self::rand_hex_char(&mut self.rng);
            }

            match p.p_type {
                ParticleType::Rain => {
                    let next_y = p.y + 0.65;
                    let ny = next_y as i32;

                    if Self::is_logo_pixel(px, ny, start_x, start_y) {
                        // 1. Trigger splashes flying in parabolic curves
                        let splash_count = self.rng.next_range(1, 3);
                        for _ in 0..splash_count {
                            let svx = (self.rng.next_range(0, 100) as f32 / 50.0) - 1.0;
                            let svy = -(0.4 + (self.rng.next_range(0, 80) as f32 / 100.0));
                            next_particles.push(WaterParticle {
                                x: p.x,
                                y: p.y - 0.5,
                                p_type: ParticleType::Splash { vx: svx, vy: svy },
                                symbol: match self.rng.next_range(0, 2) {
                                    0 => '.',
                                    _ => '`',
                                },
                            });
                        }

                        // 2. Convert to flowing slide diagonal particle (with new hex symbol)
                        let left_blocked = Self::is_logo_pixel(px - 1, ny, start_x, start_y);
                        let right_blocked = Self::is_logo_pixel(px + 1, ny, start_x, start_y);
                        let slide_dir = if left_blocked && !right_blocked {
                            1
                        } else if right_blocked && !left_blocked {
                            -1
                        } else {
                            if self.rng.next_range(0, 2) == 0 {
                                -1
                            } else {
                                1
                            }
                        };

                        p.p_type = ParticleType::Flow { slide_dir };
                        p.symbol = Self::rand_hex_char(&mut self.rng);
                        next_particles.push(p);
                    } else {
                        p.y = next_y;
                        next_particles.push(p);
                    }
                }
                ParticleType::Splash { vx, mut vy } => {
                    p.x += vx;
                    p.y += vy;
                    vy += 0.12;

                    p.p_type = ParticleType::Splash { vx, vy };
                    next_particles.push(p);
                }
                ParticleType::Flow { slide_dir } => {
                    let next_y = p.y + 0.35;
                    let next_x = p.x + (slide_dir as f32 * 0.4);
                    let ny = next_y as i32;
                    let nx = next_x as i32;

                    if Self::is_logo_pixel(nx, ny, start_x, start_y) {
                        let side_blocked =
                            Self::is_logo_pixel(nx + slide_dir as i32, ny, start_x, start_y);
                        if side_blocked {
                            p.p_type = ParticleType::Flow {
                                slide_dir: -slide_dir,
                            };
                        } else {
                            p.x = next_x;
                            p.y = next_y;
                        }
                        next_particles.push(p);
                    } else {
                        // Falls off edge -> back to Rain (with new hex symbol)!
                        p.p_type = ParticleType::Rain;
                        p.symbol = Self::rand_hex_char(&mut self.rng);
                        p.x = next_x;
                        p.y = next_y;
                        next_particles.push(p);
                    }
                }
            }
        }
        self.particles = next_particles;
    }
}

pub struct HydrologyWidget<'a> {
    pub animation: &'a HydrologyAnimation,
    pub theme: &'a Theme,
    pub render_particles: bool,
}

impl<'a> Widget for HydrologyWidget<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if self.render_particles {
            let start_x = area.x
                + (area
                    .width
                    .saturating_sub(crate::logo_data::LOGO_WIDTH as u16)
                    / 2);
            let start_y = area.y
                + (area
                    .height
                    .saturating_sub(crate::logo_data::LOGO_HEIGHT as u16)
                    / 2);

            for p in &self.animation.particles {
                let x = area.x + p.x as u16;
                let y = area.y + p.y as u16;

                if x >= area.right() || y >= area.bottom() {
                    continue;
                }

                let is_inside_logo = (p.x as i32) >= start_x as i32
                    && (p.x as i32) < (start_x as i32 + crate::logo_data::LOGO_WIDTH as i32)
                    && (p.y as i32) >= start_y as i32
                    && (p.y as i32) < (start_y as i32 + crate::logo_data::LOGO_HEIGHT as i32);

                let mut style = Style::default();
                let color = match p.p_type {
                    ParticleType::Splash { .. } => Color::Rgb(180, 230, 255),
                    ParticleType::Flow { .. } => Color::Rgb(0, 210, 255),
                    _ => Color::Rgb(70, 130, 180),
                };
                style = style.fg(color);

                if is_inside_logo {
                    let logo_col = p.x as i32 - start_x as i32;
                    let logo_row = p.y as i32 - start_y as i32;
                    let cell_data =
                        crate::logo_data::LOGO_CELLS[logo_row as usize][logo_col as usize];
                    if let Some((bg_r, bg_g, bg_b)) = cell_data.bg {
                        style = style.bg(Color::Rgb(bg_r, bg_g, bg_b));
                    }
                }

                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_symbol(&p.symbol.to_string());
                    cell.set_style(style);
                }
            }
        } else {
            let floor_row = area.bottom() as i32 - 1;
            for x_col in 0..area.width {
                let x_global = area.x + x_col;
                if x_global >= area.right() {
                    continue;
                }

                let h = self.animation.pool_heights[x_col as usize];
                let mut remaining_h = h;
                let mut current_y = floor_row;

                while remaining_h > 0.0 && current_y >= area.y as i32 {
                    let fill_fraction = remaining_h.min(1.0);
                    let symbol = if fill_fraction <= 0.0 {
                        " "
                    } else if fill_fraction < 0.125 {
                        " "
                    } else if fill_fraction < 0.25 {
                        "▂"
                    } else if fill_fraction < 0.375 {
                        "▃"
                    } else if fill_fraction < 0.5 {
                        "▄"
                    } else if fill_fraction < 0.625 {
                        "▅"
                    } else if fill_fraction < 0.75 {
                        "▆"
                    } else if fill_fraction < 0.875 {
                        "▇"
                    } else {
                        "█"
                    };

                    let depth_factor = (floor_row - current_y) as f32;
                    let color = if current_y == floor_row && remaining_h < 1.0 {
                        Color::Rgb(0, 190, 255)
                    } else if depth_factor == 0.0 {
                        Color::Rgb(0, 110, 210)
                    } else if depth_factor == 1.0 {
                        Color::Rgb(0, 60, 140)
                    } else {
                        Color::Rgb(10, 25, 75)
                    };

                    let style = Style::default().fg(color);

                    if let Some(cell) = buf.cell_mut((x_global, current_y as u16)) {
                        cell.set_symbol(symbol);
                        cell.set_style(style);
                    }

                    remaining_h -= 1.0;
                    current_y -= 1;
                }
            }
        }
    }
}

pub struct WelcomeComponent {
    pub animation: Option<HydrologyAnimation>,
}

impl WelcomeComponent {
    pub fn new() -> Self {
        Self { animation: None }
    }

    pub fn tick_animation(&mut self) {
        if let Some(ref mut anim) = self.animation {
            anim.tick();
        }
    }

    pub fn render(&mut self, frame: &mut Frame, theme: &Theme, bindings: &KeyBindings) {
        let area = frame.area();
        let buf = frame.buffer_mut();

        if self.animation.is_none() {
            self.animation = Some(HydrologyAnimation::new(area.width, area.height));
        }

        let anim = self.animation.as_mut().unwrap();
        anim.resize(area.width, area.height);

        let start_x = area.x
            + (area
                .width
                .saturating_sub(crate::logo_data::LOGO_WIDTH as u16)
                / 2);
        let start_y = area.y
            + (area
                .height
                .saturating_sub(crate::logo_data::LOGO_HEIGHT as u16)
                / 2);

        for row in 0..crate::logo_data::LOGO_HEIGHT {
            for col in 0..crate::logo_data::LOGO_WIDTH {
                let cell_data = crate::logo_data::LOGO_CELLS[row][col];
                let out_x = start_x + col as u16;
                let out_y = start_y + row as u16;

                if out_x < area.right() && out_y < area.bottom() {
                    if cell_data.fg.is_some() || cell_data.bg.is_some() {
                        let mut style = Style::default();

                        let mut has_wet_glow = false;
                        for p in &anim.particles {
                            if (p.x as i16) == out_x as i16 && (p.y as i16) == out_y as i16 {
                                if let ParticleType::Flow { .. } = p.p_type {
                                    has_wet_glow = true;
                                    break;
                                }
                            }
                        }

                        let glow_boost = if has_wet_glow { 75u16 } else { 0u16 };

                        if let Some((r, g, b)) = cell_data.fg {
                            let fg_r = (r as u16 + glow_boost).min(255) as u8;
                            let fg_g = (g as u16 + glow_boost).min(255) as u8;
                            let fg_b = (b as u16 + glow_boost).min(255) as u8;
                            style = style.fg(Color::Rgb(fg_r, fg_g, fg_b));
                        }

                        if let Some((r, g, b)) = cell_data.bg {
                            let bg_r = (r as u16 + glow_boost / 2).min(255) as u8;
                            let bg_g = (g as u16 + glow_boost / 2).min(255) as u8;
                            let bg_b = (b as u16 + glow_boost / 2).min(255) as u8;
                            style = style.bg(Color::Rgb(bg_r, bg_g, bg_b));
                        }

                        if let Some(cell) = buf.cell_mut((out_x, out_y)) {
                            cell.set_symbol(cell_data.symbol);
                            cell.set_style(style);
                        }
                    }
                }
            }
        }

        HydrologyWidget {
            animation: anim,
            theme,
            render_particles: true,
        }
        .render(area, buf);

        HydrologyWidget {
            animation: anim,
            theme,
            render_particles: false,
        }
        .render(area, buf);

        let guide_y = area.bottom().saturating_sub(1);
        let quit_key = bindings.get_shortcut_string(AppAction::Quit);
        let quit_desc = AppAction::Quit.description();
        let guide_text = format!(" [{}] {} ", quit_key, quit_desc);

        if guide_y < area.bottom() {
            let x_pos = area.x + (area.width.saturating_sub(guide_text.len() as u16) / 2);
            frame.buffer_mut().set_string(
                x_pos,
                guide_y,
                &guide_text,
                Style::default()
                    .fg(Color::Rgb(255, 255, 255))
                    .bg(Color::Rgb(20, 35, 65))
                    .bold(),
            );
        }
    }
}

impl Component for WelcomeComponent {
    fn handle_key_event(
        &mut self,
        key_event: KeyEvent,
        file_view: Option<&mut BufferedFileView>,
        bindings: &KeyBindings,
        ctx: &mut AppContext,
    ) -> crate::Result<bool> {
        let seq = vec![(key_event.code, key_event.modifiers)];
        if let crate::config::SequenceResult::Complete(action) = bindings.resolve_sequence(*ctx.input_mode, &seq) {
            self.handle_action(&action, file_view, ctx)
        } else {
            Ok(false)
        }
    }

    fn handle_action(
        &mut self,
        _action: &AppAction,
        _file_view: Option<&mut BufferedFileView>,
        _ctx: &mut AppContext,
    ) -> crate::Result<bool> {
        Ok(false)
    }
}
