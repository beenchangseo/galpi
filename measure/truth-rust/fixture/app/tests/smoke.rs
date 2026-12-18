use shape::Shape;

#[test]
fn area_of_unit_circle() {
    let c = shape::Circle::new(1.0);
    assert!(c.area() > 3.0);
}
