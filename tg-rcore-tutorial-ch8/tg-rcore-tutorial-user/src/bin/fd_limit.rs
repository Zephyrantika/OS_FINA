#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use user_lib::{close, open, OpenFlags};

// 教学目标：
// 验证 fd 表上限：0/1/2 已占用时，最多还能打开 61 个文件（槽位 3..=63），
// 第 62 次 open 必须返回 -1；随后关闭一个槽位，新 open 应复用该空洞。

const MAX_FD: usize = 64;
const FIRST_FREE_FD: isize = 3;
const OPEN_LIMIT: usize = MAX_FD - FIRST_FREE_FD as usize; // 61

#[unsafe(no_mangle)]
pub extern "C" fn main() -> i32 {
    let path = "filetest_simple\0";
    let mut fds = [0isize; OPEN_LIMIT];

    // 1. 依次占满 3..=63
    for (i, slot) in fds.iter_mut().enumerate() {
        let fd = open(path, OpenFlags::RDONLY);
        let expected = FIRST_FREE_FD + i as isize;
        if fd != expected {
            panic!("fd allocation mismatch: got {}, expected {}", fd, expected);
        }
        *slot = fd;
    }

    // 2. 达到上限后必须失败
    let overflow = open(path, OpenFlags::RDONLY);
    if overflow != -1 {
        panic!("fd limit not enforced: got {}", overflow);
    }
    println!("fd_limit: limit reached at {}", MAX_FD);

    // 3. 关闭最低槽位，验证满表情况下仍能复用空洞
    close(fds[0] as usize);
    let reused = open(path, OpenFlags::RDONLY);
    if reused != FIRST_FREE_FD {
        panic!("fd hole not reused: got {}, expected {}", reused, FIRST_FREE_FD);
    }
    close(reused as usize);

    // 4. 清理剩余 fd，避免影响同进程后续逻辑
    for &fd in fds.iter().skip(1) {
        close(fd as usize);
    }

    println!("fd_limit passed!");
    0
}
