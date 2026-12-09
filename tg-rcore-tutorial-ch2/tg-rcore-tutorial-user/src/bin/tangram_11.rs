#![no_std]
#![no_main]

//! 七巧板 “O”/“S” 逐块渲染 —— 批处理批次 11（0 基）。

use user_lib::tangram;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    tangram::render(11);
    0
}
