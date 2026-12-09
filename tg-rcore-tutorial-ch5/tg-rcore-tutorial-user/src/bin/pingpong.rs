//! 双人乒乓游戏（双进程协作版）
//!
//! 进程 A（父进程）：负责球的运动、2D 碰撞检测、计分与画面渲染；
//! 进程 B（子进程）：负责键盘扫描，把左右挡板的位置写入共享内存。
//!
//! 两个进程通过内核扩展的 mmap(MAP_SHARED, key) 映射同一批物理页，
//! 从而读写同一份游戏状态。按键：
//!   w / s —— 左挡板上移 / 下移
//!   i / k —— 右挡板上移 / 下移
//!   q     —— 退出

#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use user_lib::*;

// ─── 球场参数 ───
const W: i32 = 40; // 球场宽度（列）
const H: i32 = 20; // 球场高度（行）
const PADDLE_H: i32 = 4; // 挡板高度
const SCALE: i32 = 16; // 球坐标定点缩放（1 格 = 16 单位）
const WIN_SCORE: i32 = 5; // 先得 5 分获胜

// ─── 共享内存参数 ───
const SHM_ADDR: usize = 0x4000_0000; // 两个进程约定的共享虚拟地址
const SHM_SIZE: usize = 4096;
const SHM_KEY: usize = 0x5049_4e47; // "PING"
const MAP_SHARED: usize = 0x10; // 内核扩展：共享映射标志
const PROT_RW: usize = 0x3;
/// 内核扩展：非阻塞标准输入（无按键时读到 0xff）
const STDIN_NB: usize = 0x100;

/// 共享游戏状态（放在共享页首）
#[repr(C)]
struct Game {
    left_y: i32,  // 左挡板顶部所在行
    right_y: i32, // 右挡板顶部所在行
    ball_x: i32,  // 球 x（1/16 格）
    ball_y: i32,  // 球 y（1/16 格）
    vx: i32,      // 球水平速度
    vy: i32,      // 球垂直速度
    score_l: i32,
    score_r: i32,
    ready: i32, // 父进程完成初始化标志
    over: i32,  // 比赛结束标志
    quit: i32,  // 退出标志
    winner: i32,
}

/// 调用内核扩展的共享 mmap：flags = MAP_SHARED，offset 作为共享 key
unsafe fn shm_map() -> isize {
    native::syscall6(
        SyscallId::MMAP,
        SHM_ADDR,
        SHM_SIZE,
        PROT_RW,
        MAP_SHARED,
        usize::MAX, // fd，未使用
        SHM_KEY,
    )
}

fn push_str(buf: &mut [u8], mut n: usize, s: &str) -> usize {
    for &b in s.as_bytes() {
        buf[n] = b;
        n += 1;
    }
    n
}

fn push_int(buf: &mut [u8], mut n: usize, mut v: i32) -> usize {
    if v == 0 {
        buf[n] = b'0';
        return n + 1;
    }
    if v < 0 {
        buf[n] = b'-';
        n += 1;
        v = -v;
    }
    let mut tmp = [0u8; 12];
    let mut len = 0;
    while v > 0 {
        tmp[len] = b'0' + (v % 10) as u8;
        v /= 10;
        len += 1;
    }
    while len > 0 {
        len -= 1;
        buf[n] = tmp[len];
        n += 1;
    }
    n
}

/// 渲染一帧：整帧拼进缓冲区后一次性 write，减少系统调用次数
fn render(g: &Game) {
    let mut buf = [b' '; 1024];
    let mut n = push_str(&mut buf, 0, "\x1b[2J\x1b[H"); // 清屏 + 光标归位
    n = push_str(&mut buf, n, "SCORE   LEFT: ");
    n = push_int(&mut buf, n, g.score_l);
    n = push_str(&mut buf, n, "    RIGHT: ");
    n = push_int(&mut buf, n, g.score_r);
    n = push_str(&mut buf, n, "\n");

    let ball_col = g.ball_x / SCALE;
    let ball_row = g.ball_y / SCALE;
    for row in 0..H {
        if row == 0 || row == H - 1 {
            buf[n] = b'+';
            n += 1;
            for _ in 0..W {
                buf[n] = b'-';
                n += 1;
            }
            buf[n] = b'+';
            n += 1;
        } else {
            buf[n] = b'|';
            n += 1;
            for col in 0..W {
                let ch = if col == 2 && row >= g.left_y && row < g.left_y + PADDLE_H {
                    b'|'
                } else if col == W - 3 && row >= g.right_y && row < g.right_y + PADDLE_H {
                    b'|'
                } else if col == ball_col && row == ball_row {
                    b'O'
                } else {
                    b' '
                };
                buf[n] = ch;
                n += 1;
            }
            buf[n] = b'|';
            n += 1;
        }
        buf[n] = b'\n';
        n += 1;
    }
    n = push_str(&mut buf, n, "LEFT: w/s   RIGHT: i/k   QUIT: q\n");
    write(STDOUT, &buf[..n]);
}

fn in_paddle(row: i32, paddle_y: i32) -> bool {
    row >= paddle_y && row < paddle_y + PADDLE_H
}

/// 重新发球：dir = 1 向右，-1 向左
unsafe fn reset_ball(g: *mut Game, dir: i32) {
    (*g).ball_x = (W / 2) * SCALE;
    (*g).ball_y = (H / 2) * SCALE;
    (*g).vx = 8 * dir;
    // 依据比分交替上下发球，避免固定轨迹
    let up = ((*g).score_l + (*g).score_r) % 2 == 0;
    (*g).vy = if up { -6 } else { 6 };
}

/// 物理步进：移动球、边界与挡板碰撞、计分
unsafe fn step(g: *mut Game) {
    (*g).ball_x += (*g).vx;
    (*g).ball_y += (*g).vy;

    // 上下边界反弹
    if (*g).ball_y < SCALE {
        (*g).ball_y = SCALE;
        (*g).vy = -(*g).vy;
    }
    let bottom = (H - 2) * SCALE;
    if (*g).ball_y > bottom {
        (*g).ball_y = bottom;
        (*g).vy = -(*g).vy;
    }

    let bx = (*g).ball_x / SCALE;
    let by = (*g).ball_y / SCALE;

    // 左侧挡板碰撞：球向右反弹，命中位置影响反弹角度
    if (*g).vx < 0 && bx <= 3 && bx >= 1 && in_paddle(by, (*g).left_y) {
        (*g).vx = -(*g).vx;
        (*g).ball_x = 4 * SCALE;
        let offset = by - ((*g).left_y + PADDLE_H / 2);
        (*g).vy += offset * 3;
    }
    // 右侧挡板碰撞
    if (*g).vx > 0 && bx >= W - 4 && bx <= W - 2 && in_paddle(by, (*g).right_y) {
        (*g).vx = -(*g).vx;
        (*g).ball_x = (W - 5) * SCALE;
        let offset = by - ((*g).right_y + PADDLE_H / 2);
        (*g).vy += offset * 3;
    }
    // 限制垂直速度，避免角度过大
    if (*g).vy > 18 {
        (*g).vy = 18;
    }
    if (*g).vy < -18 {
        (*g).vy = -18;
    }

    // 球出界 → 对方得分，随后重新发球
    if (*g).ball_x < 0 {
        (*g).score_r += 1;
        reset_ball(g, 1);
    } else if (*g).ball_x > W * SCALE {
        (*g).score_l += 1;
        reset_ball(g, -1);
    }

    if (*g).score_l >= WIN_SCORE || (*g).score_r >= WIN_SCORE {
        (*g).over = 1;
        (*g).winner = if (*g).score_l > (*g).score_r { 1 } else { 2 };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> i32 {
    // 先 fork，再各自映射共享页：避免子进程继承父进程的私有副本
    let pid = fork();
    if pid < 0 {
        println!("fork failed");
        return -1;
    }

    let ret = unsafe { shm_map() };
    if ret != 0 {
        println!("shared mmap failed: {}", ret);
        return -1;
    }
    let g = SHM_ADDR as *mut Game;

    if pid == 0 {
        // ─── 子进程：键盘输入进程 ───
        unsafe {
            // 等待父进程完成状态初始化
            while (*g).ready == 0 {
                sched_yield();
            }
            loop {
                // 非阻塞读取；无按键时得到 0xff，主动让出 CPU 给物理进程
                let mut c = [0xffu8; 1];
                read(STDIN_NB, &mut c);
                match c[0] {
                    b'w' => (*g).left_y -= 1,
                    b's' => (*g).left_y += 1,
                    b'i' => (*g).right_y -= 1,
                    b'k' => (*g).right_y += 1,
                    b'q' => {
                        (*g).quit = 1;
                        break;
                    }
                    _ => {}
                }
                // 挡板限制在球场内
                if (*g).left_y < 1 {
                    (*g).left_y = 1;
                }
                if (*g).left_y > H - 1 - PADDLE_H {
                    (*g).left_y = H - 1 - PADDLE_H;
                }
                if (*g).right_y < 1 {
                    (*g).right_y = 1;
                }
                if (*g).right_y > H - 1 - PADDLE_H {
                    (*g).right_y = H - 1 - PADDLE_H;
                }
                if (*g).quit != 0 || (*g).over != 0 {
                    break;
                }
                sched_yield();
            }
        }
        0
    } else {
        // ─── 父进程：物理 + 渲染进程 ───
        unsafe {
            (*g).left_y = (H - PADDLE_H) / 2;
            (*g).right_y = (H - PADDLE_H) / 2;
            (*g).score_l = 0;
            (*g).score_r = 0;
            (*g).over = 0;
            (*g).quit = 0;
            (*g).winner = 0;
            reset_ball(g, 1);
            (*g).ready = 1;
        }

        loop {
            unsafe {
                step(g);
                render(&*g);
                if (*g).over != 0 || (*g).quit != 0 {
                    break;
                }
            }
            sleep(20); // 约 20ms/帧，兼顾可玩性与 CPU 让出
        }

        unsafe {
            if (*g).over != 0 {
                println!("GAME OVER! Winner: player {}", (*g).winner);
            } else {
                println!("Player quit. Final score L:{} R:{}", (*g).score_l, (*g).score_r);
            }
        }
        let mut code: i32 = 0;
        waitpid(pid, &mut code);
        0
    }
}
