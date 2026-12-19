//! Material with hand-written answers. When lines move, fix expected*.jsonl too.
mod area;
pub mod solid;
#[path = "odd/units_impl.rs"]
pub mod units;
#[cfg(windows)]
mod win;

pub use crate::area::circle_area;
pub use crate::solid::Cube;

include!(concat!(env!("OUT_DIR"), "/table.rs"));

pub trait Shape {
    fn area(&self) -> f64;

    fn name(&self) -> String {
        String::from("shape")
    }

    fn describe(&self) -> String {
        join(&self.name(), self.area())
    }
}

pub struct Circle(pub f64);

pub struct Rect {
    pub w: f64,
    pub h: f64,
}

pub enum Kind {
    Round(f64),
    Boxy(f64, f64),
    Empty,
}

impl Circle {
    pub fn new(r: f64) -> Self {
        Self(clamp(r))
    }

    pub fn unit() -> Self {
        Self::new(1.0)
    }

    pub fn radius(&self) -> f64 {
        self.0
    }

    pub fn scaled(&self, k: f64) -> Circle {
        Circle(self.radius() * k)
    }
}

impl Shape for Circle {
    fn area(&self) -> f64 {
        circle_area(self.0)
    }

    fn name(&self) -> String {
        "circle".to_string()
    }
}

impl Shape for Rect {
    fn area(&self) -> f64 {
        self.w * self.h
    }
}

pub fn total<S: Shape>(items: &[S]) -> f64 {
    items.iter().map(|s| s.area()).sum()
}

pub fn largest(items: &[Box<dyn Shape>]) -> f64 {
    let mut best = 0.0;
    for item in items {
        best = f64::max(best, item.area());
    }
    best
}

pub fn table_size() -> usize {
    generated_len()
}

#[cfg(windows)]
pub fn platform() -> f64 {
    win::beep();
    1.0
}

fn clamp(r: f64) -> f64 {
    if r < 0.0 { 0.0 } else { r }
}

fn join(name: &str, area: f64) -> String {
    format!("{} {}", name, area)
}
