#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use user_lib::{close, open, OpenFlags};

// 教学目标：
// 反复 open/close 同一文件，验证内核是否复用已关闭的 fd 槽位。
// 正确实现下，除 stdin/stdout/stderr 外的首个 fd 应始终为 3。

const ROUNDS: usize = 1000;
const FIRST_FREE_FD: isize = 3;

#[unsafe(no_mangle)]
pub extern "C" fn main() -> i32 {
    let path = "filetest_simple\0";
    for i in 0..ROUNDS {
        let fd = open(path, OpenFlags::RDONLY);
        if fd < 0 {
            panic!("open failed at round {}", i);
        }
        if fd != FIRST_FREE_FD {
            panic!("fd not reused: got {}, expected {} (round {})", fd, FIRST_FREE_FD, i);
        }
        close(fd as usize);
    }
    println!("fd_reuse passed!");
    0
}
