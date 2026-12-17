use rust_scaffold::math::geometry::{same_area, square_perimeter};
use rust_scaffold::math::Rectangle;

fn main() {
    let rect = Rectangle::new(6, 7);
    println!("矩形 = {:?}", rect);
    println!("面积 = {}, 是正方形 = {}", rect.area(), rect.is_square());

    println!("边长 5 的正方形周长 = {}", square_perimeter(5));

    let other = Rectangle::new(7, 6);
    println!("两个矩形面积相等 = {}", same_area(&rect, &other));
}
