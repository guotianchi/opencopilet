/// 问候类型，演示库根模块也能直接放公共类型。
pub struct Greeter {
    greeting: String,
}

impl Greeter {
    /// 创建问候者。
    pub fn new(greeting: &str) -> Self {
        Self {
            greeting: greeting.to_string(),
        }
    }

    /// 生成问候语。
    pub fn greet(&self, name: &str) -> String {
        format!("{}, {}!", self.greeting, name)
    }
}
