// The edges of the contract: a parenthesized name, a calling expression that is not a path, an r# name, a closure held in a const, and a qualified path.
use shape::{Circle, Shape};

const TWICE: fn(f64) -> f64 = |x| x * 2.0;

pub struct Holder {
    pub f: fn(f64) -> f64,
}

fn r#match(x: f64) -> f64 {
    x
}

fn pick() -> fn(f64) -> f64 {
    r#match
}

pub fn edges(c: &Circle, h: &Holder) -> f64 {
    let a = (r#match)(1.0);
    let b = (|x: f64| x + 1.0)(a);
    let d = (h.f)(b);
    let e = pick()(d);
    let g = TWICE(e);
    let i = <Circle as Shape>::area(c);
    let j = Shape::name(c).len();
    let k = ::shape::total::<Circle>(&[]);
    g + i + j as f64 + k
}

#[derive(marks::Label)]
pub struct Badge;

pub fn chain(b: &Badge) -> usize {
    let text = b.label();
    let first = text.len();
    first + b.label().trim().len()
}

#[cfg(not(test))]
pub fn quiet() -> f64 {
    r#match(0.0)
}

#[cfg(target_os = "linux")]
pub fn tux() -> fn(f64) -> f64 {
    pick()
}

pub fn tall() -> f64 {
    Circle::unit()
        .scaled(3.0)
        .radius()
}

#[cfg(test)]
fn seen(c: Option<Circle>) -> bool {
    matches!(c, Some(inner) if inner.radius() > 0.0)
}

/// A function with a doc comment.
/// The first line of the declaration is the line with pub.
#[inline]
pub fn noted() -> f64 {
    tall()
}

pub fn reads() -> f64 {
    noted()
}
