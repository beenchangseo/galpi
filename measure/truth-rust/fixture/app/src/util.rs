pub fn helper() -> i32 {
    1 + inner::two()
}

mod inner {
    pub fn two() -> i32 {
        2
    }
}

pub mod odd;
