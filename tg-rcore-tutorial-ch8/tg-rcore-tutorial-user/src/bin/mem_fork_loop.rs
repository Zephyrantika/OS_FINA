#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use user_lib::{exit, fork, waitpid};

// 教学目标：
// 反复 fork/exit/wait，验证进程退出后地址空间与物理页是否被回收。
// 若内核只做“深拷贝”而不回收，物理内存会随轮次线性增长并最终耗尽。

const ROUNDS: usize = 2000;

#[unsafe(no_mangle)]
pub extern "C" fn main() -> i32 {
    for i in 0..ROUNDS {
        let pid = fork();
        if pid == 0 {
            exit(0);
        } else if pid > 0 {
            let mut code: i32 = 0;
            let waited = waitpid(pid, &mut code);
            if waited != pid {
                panic!("waitpid returned {} but child pid is {} (round {})", waited, pid, i);
            }
        } else {
            panic!("fork failed at round {}", i);
        }
        if i % 200 == 0 {
            println!("mem_fork_loop: {} rounds", i);
        }
    }
    println!("mem_fork_loop passed!");
    0
}
