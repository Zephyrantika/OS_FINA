#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use user_lib::{exit, fork, thread_create, waitpid};

// 教学目标：
// 在反复“创建进程 -> 批量创建线程 -> 线程退出 -> 进程退出”的循环中，
// 验证线程栈与进程地址空间在进程结束时是否被完整回收。
//
// 说明：子进程创建线程后直接退出，由内核在最后一个线程退出时回收进程；
// 父进程 waitpid 子进程即可保证每轮回收完成后再进入下一轮。

const ROUNDS: usize = 800;
const THREADS: usize = 4;

fn worker() -> isize {
    // 触碰栈页，确保线程确实使用了独立用户栈。
    let mut buf = [0u8; 1024];
    buf[0] = 1;
    buf[1023] = 2;
    if buf[0] as isize + buf[1023] as isize != 3 {
        exit(1);
    }
    exit(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> i32 {
    for i in 0..ROUNDS {
        let pid = fork();
        if pid == 0 {
            for _ in 0..THREADS {
                let tid = thread_create(worker as *const () as usize, 0);
                if tid <= 0 {
                    panic!("thread_create failed at round {}", i);
                }
            }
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
        if i % 100 == 0 {
            println!("thread_churn: {} rounds", i);
        }
    }
    println!("thread_churn passed!");
    0
}
