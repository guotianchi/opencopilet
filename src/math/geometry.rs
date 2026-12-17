/// 计算正方形周长。
///
/// 用 `super::` 访问父模块（math）里的私有函数 `double`。
pub fn square_perimeter(side: u32) -> u32 {
    super::double(2 * side)
}

/// 判断两个矩形是否面积相等，演示在嵌套模块里使用父模块的类型。
pub fn same_area(a: &super::Rectangle, b: &super::Rectangle) -> bool {
    a.area() == b.area()
}
