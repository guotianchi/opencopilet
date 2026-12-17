use super::*;

#[test]
fn area_is_correct() {
    assert_eq!(math::area(3, 4), 12);
}

#[test]
fn rectangle_area_and_square() {
    let rect = math::Rectangle::new(5, 5);
    assert_eq!(rect.area(), 25);
    assert!(rect.is_square());
}

#[test]
fn double_twice_uses_private_helper() {
    assert_eq!(math::double_twice(3), 12);
}

#[test]
fn greeter_formats_message() {
    let greeter = Greeter::new("Hello");
    assert_eq!(greeter.greet("Alice"), "Hello, Alice!");
}

#[test]
fn nested_module_is_reachable() {
    assert_eq!(math::geometry::square_perimeter(3), 12);

    let a = math::Rectangle::new(2, 6);
    let b = math::Rectangle::new(3, 4);
    assert!(math::geometry::same_area(&a, &b));
}
