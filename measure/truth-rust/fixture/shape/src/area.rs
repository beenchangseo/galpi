use std::f64::consts::PI;

pub fn circle_area(r: f64) -> f64 {
    PI * square(r)
}

fn square(x: f64) -> f64 {
    x * x
}
