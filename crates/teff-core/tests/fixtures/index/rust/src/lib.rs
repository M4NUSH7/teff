use crate::math::mul;

pub fn add(a: i32, b: i32) -> i32 {
    mul(a, b) + a
}

mod inner {
    pub fn hidden() {}
}
