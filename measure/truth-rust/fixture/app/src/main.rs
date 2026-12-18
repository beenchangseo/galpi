mod util;

use marks::Label;
use shape::{
    Circle, Cube,
    Kind::{self, *},
    Rect, Shape,
    solid::*,
    units::{Meters, to_cm as cm},
};

#[derive(Label)]
struct Tag;

#[derive(Clone, Default)]
struct Config {
    depth: u32,
}

fn run(apply: fn(f64) -> f64) -> f64 {
    let c = Circle::new(2.0);
    let r = Rect { w: 1.0, h: 2.0 };
    let double = |x: f64| x * 2.0;
    let sum = c.area()
        + r.area();
    let names = c.name() + &r.name() + &c.describe();
    let chained = Circle::unit().scaled(2.0).radius();
    let kinds = [Round(1.0), Kind::Boxy(1.0, 2.0), Kind::Empty];
    let boxed: Vec<Box<dyn Shape>> = vec![Box::new(Circle::unit()), Box::new(r)];
    for s in &boxed {
        println!("{} {}", names, s.area());
    }
    let cube = Cube::new(cm(Meters(1.0)));
    let config = Config::default();
    let copy = config.clone();
    std::mem::drop(kinds);
    apply(double(sum)) + chained + cube.volume() + shape::circle_area(copy.depth as f64)
}

#[cfg(target_os = "windows")]
fn only_windows() -> i32 {
    util::helper()
}

fn main() {
    let total = run(f64::abs) + shape::total(&[Circle::unit()]);
    shape::platform();
    Tag.label();
    missing!(lost(1), Tag.gone());
    assert_eq!(util::helper(), 3);
    let _ = total;
}
