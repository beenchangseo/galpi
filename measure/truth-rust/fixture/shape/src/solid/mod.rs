use crate::{Circle, Shape};

pub struct Cube {
    pub side: f64,
    pub base: Circle,
}

impl Cube {
    pub fn new(side: f64) -> Cube {
        Cube { side, base: Circle::new(side) }
    }

    pub fn volume(&self) -> f64 {
        self.side.powi(3)
    }

    pub fn base_area(&self) -> f64 {
        self.base.area()
    }
}
