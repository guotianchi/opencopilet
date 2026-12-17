use std::collections::HashMap;

use rust_scaffold::Greeter;

fn main() {
    let greeter = Greeter::new("Hello");
    println!("{}", greeter.greet("来自 greet bin"));

        let mut v = vec![1, 2, 3, 4, 5];
  


   enum SpreadsheetCell {
        Int(i32),
        Float(f64),
        Text(String),
    }

    let row = vec![
        SpreadsheetCell::Int(3),
        SpreadsheetCell::Text(String::from("blue")),
        SpreadsheetCell::Float(10.12),
    ];
    for cell in &row {
        match cell {
            SpreadsheetCell::Int(i) => println!("整数: {i}"),
            SpreadsheetCell::Float(f) => println!("浮点: {f}"),
            SpreadsheetCell::Text(t) => println!("文本: {t}"),
        }
    }
    if let SpreadsheetCell::Text( ref t) = row[1] {
        println!("文本: {t}");
    }


    print!("************");
   
}
