// 계약의 가장자리다: 괄호로 싼 이름, 경로가 아닌 부르는 식, r# 이름, const 에 담은 클로저, 한정 경로.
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

/// 문서 주석이 붙은 함수다.
/// 선언의 첫 줄은 pub 이 적힌 줄이다.
#[inline]
pub fn noted() -> f64 {
    tall()
}

pub fn reads() -> f64 {
    noted()
}
