/// 几何子模块：演示模块嵌套，文件路径为 src/math/geometry.rs。
pub mod geometry;

/// 计算矩形面积。
pub fn area(width: u32, height: u32) -> u32 {
    width * height
}

/// 矩形类型，字段私有，只能通过关联函数和方法访问。
#[derive(Debug)]
pub struct Rectangle {
    width: u32,
    height: u32,
}

impl Rectangle {
    /// 创建矩形，这是关联函数，用 `Rectangle::new(...)` 调用。
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// 计算面积，这是方法，用 `rect.area()` 调用。
    pub fn area(&self) -> u32 {
        self.width * self.height
    }

    /// 判断是否为正方形。
    pub fn is_square(&self) -> bool {
        self.width == self.height
    }
}

/// 私有函数：外部 crate 无法访问，只能在本模块内使用。
fn double(x: u32) -> u32 {
    x * 2
}

/// 公开函数，内部调用了私有函数。
pub fn double_twice(x: u32) -> u32 {
    double(double(x))
}
