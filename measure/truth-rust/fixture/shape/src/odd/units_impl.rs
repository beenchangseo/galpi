pub struct Meters(pub f64);

pub fn to_cm(m: Meters) -> f64 {
    m.0 * 100.0
}

macro_rules! twice {
    ($e:expr) => {
        double($e)
    };
}

macro_rules! getter {
    ($name:ident, $value:expr) => {
        pub fn $name() -> f64 {
            $value
        }
    };
}

getter!(inch, 2.54);

pub fn double(x: f64) -> f64 {
    x + x
}

pub fn four(m: f64) -> f64 {
    twice!(to_cm(Meters(m))) + inch()
}
