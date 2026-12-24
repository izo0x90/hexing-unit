use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
    widgets::Widget,
};

use crate::config::{AppAction, KeyBindings, Theme};
use crate::ui::{AppContext, Component};

fn to_color(c: (u8, u8, u8)) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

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
            .wrapping_mul(crate::config::RNG_MULT)
            .wrapping_add(crate::config::RNG_ADD);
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
            rng: SimpleRng::new(crate::config::DEFAULT_RNG_SEED),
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
        let val = rng.next_range(0, crate::config::HEX_RADIX);
        if val < crate::config::HEX_NUM_DIGITS {
            (b'0' + val as u8) as char
        } else {
            (b'A' + (val - crate::config::HEX_NUM_DIGITS) as u8) as char
        }
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if self.height == 0 || self.width == 0 {
            return;
        }

        self.update_pool_physics();
        self.update_particles();
    }

    fn update_pool_physics(&mut self) {
        let damping = 0.95f32;
        let tension = 0.12f32;
        let mut accelerations = vec![0.0f32; self.width as usize];
        for x in 0..self.width as usize {
            let left = if x > 0 { self.pool_heights[x - 1] } else { self.pool_heights[x] };
            let right = if x < (self.width as usize - 1) { self.pool_heights[x + 1] } else { self.pool_heights[x] };
            accelerations[x] = (left + right - 2.0 * self.pool_heights[x]) * tension;
        }
        for x in 0..self.width as usize {
            self.pool_velocities[x] = (self.pool_velocities[x] + accelerations[x]) * damping;
            self.pool_heights[x] = (self.pool_heights[x] + self.pool_velocities[x] - 0.012).max(0.0);
        }
    }

    fn update_particles(&mut self) {
        let start_x = (self.width as i32 - crate::logo_data::LOGO_WIDTH as i32) / 2;
        let start_y = (self.height as i32 - crate::logo_data::LOGO_HEIGHT as i32) / 2;
        let mut next_particles = Vec::new();

        self.spawn_rain_droplets(&mut next_particles);

        let old_particles = std::mem::take(&mut self.particles);
        for mut p in old_particles {
            let px = p.x as i32;
            let py = p.y as i32;
            if px < 0 || px >= self.width as i32 {
                continue;
            }

            if self.is_absorbed_by_pool(px, py) {
                self.absorb_particle(px, p.p_type);
                continue;
            }

            if self.tick.is_multiple_of(crate::config::FLICKER_INTERVAL)
                && (p.p_type == ParticleType::Rain || matches!(p.p_type, ParticleType::Flow { .. }))
            {
                p.symbol = Self::rand_hex_char(&mut self.rng);
            }

            self.step_particle(p, px, start_x, start_y, &mut next_particles);
        }
        self.particles = next_particles;
    }

    fn spawn_rain_droplets(&mut self, next_particles: &mut Vec<WaterParticle>) {
        let spawn_chance = (self.width as u32 / crate::config::SPAWN_CHANCE_DIVISOR).max(1);
        for _ in 0..self.rng.next_range(1, spawn_chance) {
            let rx = self.rng.next_range(0, self.width as u32) as f32;
            next_particles.push(WaterParticle {
                x: rx,
                y: 0.0,
                p_type: ParticleType::Rain,
                symbol: Self::rand_hex_char(&mut self.rng),
            });
        }
    }

    fn is_absorbed_by_pool(&self, px: i32, py: i32) -> bool {
        let pool_level = self.pool_heights[px as usize];
        let floor_y = self.height as i32 - 1 - (pool_level as i32);
        py >= floor_y || py >= self.height as i32 - 1
    }

    fn absorb_particle(&mut self, px: i32, p_type: ParticleType) {
        let splash_force = match p_type {
            ParticleType::Rain => 0.06f32,
            ParticleType::Splash { vy, .. } => (vy.abs() * 0.02).min(0.04),
            _ => 0.03f32,
        };
        self.pool_heights[px as usize] = (self.pool_heights[px as usize] + splash_force).min(2.2);

        if px > 0 {
            self.pool_velocities[px as usize - 1] += splash_force * 0.5;
        }
        if px < self.width as i32 - 1 {
            self.pool_velocities[px as usize + 1] += splash_force * 0.5;
        }
    }

    fn step_particle(
        &mut self,
        p: WaterParticle,
        px: i32,
        start_x: i32,
        start_y: i32,
        next_particles: &mut Vec<WaterParticle>,
    ) {
        match p.p_type {
            ParticleType::Rain => self.step_rain_particle(p, px, start_x, start_y, next_particles),
            ParticleType::Splash { vx, vy } => self.step_splash_particle(p, vx, vy, next_particles),
            ParticleType::Flow { slide_dir } => self.step_flow_particle(p, slide_dir, start_x, start_y, next_particles),
        }
    }

    fn step_rain_particle(
        &mut self,
        mut p: WaterParticle,
        px: i32,
        start_x: i32,
        start_y: i32,
        next_particles: &mut Vec<WaterParticle>,
    ) {
        let next_y = p.y + 0.65;
        let ny = next_y as i32;

        if Self::is_logo_pixel(px, ny, start_x, start_y) {
            self.spawn_splash_effects(p.x, p.y, next_particles);

            let left_blocked = Self::is_logo_pixel(px - 1, ny, start_x, start_y);
            let right_blocked = Self::is_logo_pixel(px + 1, ny, start_x, start_y);
            let slide_dir = if left_blocked && !right_blocked {
                1
            } else if right_blocked && !left_blocked {
                -1
            } else if self.rng.next_range(0, 2) == 0 {
                -1
            } else {
                1
            };

            p.p_type = ParticleType::Flow { slide_dir };
            p.symbol = Self::rand_hex_char(&mut self.rng);
            next_particles.push(p);
        } else {
            p.y = next_y;
            next_particles.push(p);
        }
    }

    fn spawn_splash_effects(&mut self, px: f32, py: f32, next_particles: &mut Vec<WaterParticle>) {
        let splash_count = self.rng.next_range(1, crate::config::MAX_SPLASH_COUNT);
        for _ in 0..splash_count {
            let svx = (self.rng.next_range(0, crate::config::SPLASH_RANGE_X) as f32 / 50.0) - 1.0;
            let svy = -(0.4 + (self.rng.next_range(0, crate::config::SPLASH_RANGE_Y) as f32 / 100.0));
            next_particles.push(WaterParticle {
                x: px,
                y: py - 0.5,
                p_type: ParticleType::Splash { vx: svx, vy: svy },
                symbol: if self.rng.next_range(0, 2) == 0 { '.' } else { '`' },
            });
        }
    }

    fn step_splash_particle(
        &self,
        mut p: WaterParticle,
        vx: f32,
        mut vy: f32,
        next_particles: &mut Vec<WaterParticle>,
    ) {
        p.x += vx;
        p.y += vy;
        vy += 0.12;
        p.p_type = ParticleType::Splash { vx, vy };
        next_particles.push(p);
    }

    fn step_flow_particle(
        &mut self,
        mut p: WaterParticle,
        slide_dir: i8,
        start_x: i32,
        start_y: i32,
        next_particles: &mut Vec<WaterParticle>,
    ) {
        let next_y = p.y + 0.35;
        let next_x = p.x + (slide_dir as f32 * 0.4);
        let ny = next_y as i32;
        let nx = next_x as i32;

        if Self::is_logo_pixel(nx, ny, start_x, start_y) {
            let side_blocked = Self::is_logo_pixel(nx + slide_dir as i32, ny, start_x, start_y);
            if side_blocked {
                p.p_type = ParticleType::Flow { slide_dir: -slide_dir };
            } else {
                p.x = next_x;
                p.y = next_y;
            }
            next_particles.push(p);
        } else {
            p.p_type = ParticleType::Rain;
            p.symbol = Self::rand_hex_char(&mut self.rng);
            p.x = next_x;
            p.y = next_y;
            next_particles.push(p);
        }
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
            self.render_particles_layer(area, buf);
        } else {
            self.render_pool_layer(area, buf);
        }
    }
}

impl<'a> HydrologyWidget<'a> {
    fn render_particles_layer(&self, area: Rect, buf: &mut Buffer) {
        let start_x = area.x + (area.width.saturating_sub(crate::logo_data::LOGO_WIDTH as u16) / 2);
        let start_y = area.y + (area.height.saturating_sub(crate::logo_data::LOGO_HEIGHT as u16) / 2);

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

            let color = match p.p_type {
                ParticleType::Splash { .. } => to_color(crate::config::COLOR_SPLASH),
                ParticleType::Flow { .. } => to_color(crate::config::COLOR_FLOW),
                _ => to_color(crate::config::COLOR_RAIN),
            };
            let mut style = Style::default().fg(color);

            if is_inside_logo {
                let logo_col = p.x as i32 - start_x as i32;
                let logo_row = p.y as i32 - start_y as i32;
                let cell_data = crate::logo_data::LOGO_CELLS[logo_row as usize][logo_col as usize];
                if let Some((bg_r, bg_g, bg_b)) = cell_data.bg {
                    style = style.bg(Color::Rgb(bg_r, bg_g, bg_b));
                }
            }

            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(&p.symbol.to_string());
                cell.set_style(style);
            }
        }
    }

    fn render_pool_layer(&self, area: Rect, buf: &mut Buffer) {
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
                let symbol = Self::pool_symbol_for_fraction(fill_fraction);
                let depth_factor = (floor_row - current_y) as f32;
                let color = if current_y == floor_row && remaining_h < 1.0 {
                    to_color(crate::config::COLOR_POOL_SURFACE)
                } else if depth_factor == 0.0 {
                    to_color(crate::config::COLOR_POOL_SHALLOW)
                } else if depth_factor == 1.0 {
                    to_color(crate::config::COLOR_POOL_MID)
                } else {
                    to_color(crate::config::COLOR_POOL_DEEP)
                };

                if let Some(cell) = buf.cell_mut((x_global, current_y as u16)) {
                    cell.set_symbol(symbol);
                    cell.set_style(Style::default().fg(color));
                }

                remaining_h -= 1.0;
                current_y -= 1;
            }
        }
    }

    fn pool_symbol_for_fraction(fraction: f32) -> &'static str {
        if fraction <= 0.0 {
            " "
        } else if fraction < 0.125 {
            " "
        } else if fraction < 0.25 {
            "▂"
        } else if fraction < 0.375 {
            "▃"
        } else if fraction < 0.5 {
            "▄"
        } else if fraction < 0.625 {
            "▅"
        } else if fraction < 0.75 {
            "▆"
        } else if fraction < 0.875 {
            "▇"
        } else {
            "█"
        }
    }
}

pub struct WelcomeComponent {
    pub animation: Option<HydrologyAnimation>,
}

impl Default for WelcomeComponent {
    fn default() -> Self {
        Self::new()
    }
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

    pub fn render(
        &mut self,
        frame: &mut Frame,
        theme: &Theme,
        bindings: &KeyBindings,
        show_welcome_hints: bool,
    ) {
        let area = frame.area();
        let buf = frame.buffer_mut();

        let anim = self
            .animation
            .get_or_insert_with(|| HydrologyAnimation::new(area.width, area.height));
        anim.resize(area.width, area.height);

        let start_x = area.x + (area.width.saturating_sub(crate::logo_data::LOGO_WIDTH as u16) / 2);
        let start_y = area.y + (area.height.saturating_sub(crate::logo_data::LOGO_HEIGHT as u16) / 2);

        Self::render_logo_grid(area, buf, anim, start_x, start_y);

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

        self.render_guide_footer(frame, bindings, area, show_welcome_hints);
    }

    fn render_logo_grid(
        area: Rect,
        buf: &mut Buffer,
        anim: &HydrologyAnimation,
        start_x: u16,
        start_y: u16,
    ) {
        for row in 0..crate::logo_data::LOGO_HEIGHT {
            for col in 0..crate::logo_data::LOGO_WIDTH {
                let cell_data = crate::logo_data::LOGO_CELLS[row][col];
                let out_x = start_x + col as u16;
                let out_y = start_y + row as u16;

                if out_x < area.right()
                    && out_y < area.bottom()
                    && (cell_data.fg.is_some() || cell_data.bg.is_some())
                {
                    Self::render_logo_cell(buf, anim, cell_data, out_x, out_y);
                }
            }
        }
    }

    fn render_logo_cell(
        buf: &mut Buffer,
        anim: &HydrologyAnimation,
        cell_data: crate::logo_data::LogoCell,
        out_x: u16,
        out_y: u16,
    ) {
        let mut has_wet_glow = false;
        for p in &anim.particles {
            if (p.x as i16) == out_x as i16
                && (p.y as i16) == out_y as i16
                && let ParticleType::Flow { .. } = p.p_type
            {
                has_wet_glow = true;
                break;
            }
        }

        let glow_boost = if has_wet_glow { crate::config::GLOW_BOOST_MAX } else { 0u16 };
        let mut style = Style::default();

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

    fn render_guide_footer(
        &self,
        frame: &mut Frame,
        bindings: &KeyBindings,
        area: Rect,
        show_welcome_hints: bool,
    ) {
        if !show_welcome_hints {
            return;
        }
        let guide_y = area.bottom().saturating_sub(1);
        let open_key = bindings.get_shortcut_string(AppAction::ToggleFuzzyFinder);
        let help_key = bindings.get_shortcut_string(AppAction::ShowHelpModal);
        let quit_key = bindings.get_shortcut_string(AppAction::Quit);
        let guide_text = format!(
            " [{}] Open File  [{}] Help  [{}] {} ",
            open_key,
            help_key,
            quit_key,
            AppAction::Quit.description()
        );

        if guide_y < area.bottom() {
            let x_pos = area.x + (area.width.saturating_sub(guide_text.len() as u16) / 2);
            frame.buffer_mut().set_string(
                x_pos,
                guide_y,
                &guide_text,
                Style::default()
                    .fg(to_color(crate::config::COLOR_GUIDE_FG))
                    .bg(to_color(crate::config::COLOR_GUIDE_BG))
                    .bold(),
            );
        }
    }
}

impl Component for WelcomeComponent {
    fn handle_action(&mut self, _action: &AppAction, _ctx: &mut AppContext) -> crate::Result<bool> {
        Ok(false)
    }
}
