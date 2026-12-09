//! 练习 5：用户态贪吃蛇游戏
//!
//! 运行方式（在 tg-rcore-tutorial-ch3 目录）：
//! - 轮询式输入：`cargo run --features snake`
//! - 中断式输入：`cargo run --features snake-irq`
//!
//! 操作：W/A/S/D 或方向键控制方向，Q 退出。
//!
//! 本程序不依赖内核的输入模式：它只调用 `read(STDIN, buf)` 非阻塞地取按键，
//! 字符究竟由内核“主动查询 UART”还是“UART 中断提前放入缓冲区”提供，
//! 对用户态完全透明——这正是练习 5 想验证的分层设计。

#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use user_lib::{STDIN, exit, get_time, read, sleep};

/// 游戏区域宽度（不含边框）。
const W: i32 = 28;
/// 游戏区域高度（不含边框）。
const H: i32 = 14;
/// 贪吃蛇最大长度（同时也是静态数组容量）。
const MAX_LEN: usize = 64;
/// 每走一步的时间间隔（毫秒）。
const TICK_MS: isize = 260;

/// 方向：用 (dx, dy) 表示。
#[derive(Clone, Copy, PartialEq)]
struct Dir {
    dx: i32,
    dy: i32,
}

/// 游戏状态。
struct Game {
    /// 蛇身坐标，`body[0]` 是蛇头，后面依次是身体。
    body: [(i32, i32); MAX_LEN],
    /// 当前长度。
    len: usize,
    /// 当前前进方向。
    dir: Dir,
    /// 本帧待生效的方向（避免一帧内连续转向导致 180 度掉头）。
    next_dir: Dir,
    /// 食物坐标。
    food: (i32, i32),
    /// 得分（每吃一个食物 +10）。
    score: usize,
    /// 伪随机种子。
    seed: u32,
}

impl Game {
    /// 生成一局新游戏。
    fn new() -> Self {
        let seed = (get_time() as u32) | 1;
        let mut game = Self {
            body: [(0, 0); MAX_LEN],
            len: 3,
            dir: Dir { dx: 1, dy: 0 },
            next_dir: Dir { dx: 1, dy: 0 },
            food: (0, 0),
            score: 0,
            seed,
        };
        // 初始蛇身水平放在中间偏左的位置，蛇头朝右。
        let cy = H / 2;
        for i in 0..3 {
            game.body[i] = (5 - i as i32, cy);
        }
        game.food = game.random_free_cell();
        game
    }

    /// 线性同余伪随机数（不引入额外依赖）。
    fn rand(&mut self) -> u32 {
        self.seed = self.seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        self.seed >> 8
    }

    /// 随机找一个不在蛇身上的格子放食物。
    fn random_free_cell(&mut self) -> (i32, i32) {
        loop {
            let x = (self.rand() as i32) % W;
            let y = (self.rand() as i32) % H;
            if !self.body[..self.len].contains(&(x, y)) {
                return (x, y);
            }
        }
    }

    /// 根据按键更新“下一帧方向”。
    ///
    /// 禁止直接掉头（例如当前向右时不能立刻向左），否则蛇会咬到自己。
    fn handle_key(&mut self, key: u8) -> bool {
        let d = match key {
            b'w' | b'W' => Some(Dir { dx: 0, dy: -1 }),
            b's' | b'S' => Some(Dir { dx: 0, dy: 1 }),
            b'a' | b'A' => Some(Dir { dx: -1, dy: 0 }),
            b'd' | b'D' => Some(Dir { dx: 1, dy: 0 }),
            _ => None,
        };
        if let Some(d) = d {
            // 长度大于 1 时不允许反向
            if !(d.dx == -self.dir.dx && d.dy == -self.dir.dy) || self.len == 1 {
                self.next_dir = d;
            }
        }
        // 返回 false 表示请求退出
        !matches!(key, b'q' | b'Q')
    }

    /// 前进一格；返回 false 表示撞墙或撞到自己，游戏结束。
    fn step(&mut self) -> bool {
        self.dir = self.next_dir;
        let (hx, hy) = self.body[0];
        let nx = hx + self.dir.dx;
        let ny = hy + self.dir.dy;

        // 撞墙判定
        if nx < 0 || nx >= W || ny < 0 || ny >= H {
            return false;
        }
        // 撞自己判定（尾巴这一格下一帧会移开，这里从简，按撞到处理）
        let eat = (nx, ny) == self.food;
        let body_len = if eat { self.len } else { self.len - 1 };
        if self.body[..body_len].contains(&(nx, ny)) {
            return false;
        }

        // 身体整体后移一格，再把新蛇头写到最前面
        let mut i = self.len.min(MAX_LEN - 1);
        while i > 0 {
            self.body[i] = self.body[i - 1];
            i -= 1;
        }
        self.body[0] = (nx, ny);

        if eat {
            // 吃到食物：长度 +1、加分、重新放置食物
            if self.len < MAX_LEN {
                self.len += 1;
                self.body[self.len - 1] = self.body[self.len - 2];
            }
            self.score += 10;
            self.food = self.random_free_cell();
        }
        true
    }

    /// 绘制一帧。
    ///
    /// 使用 ANSI 转义序列：`\x1b[2J` 清屏、`\x1b[H` 光标归位、
    /// `\x1b[1;32m` 等设置颜色。终端（QEMU UART）会解释这些序列。
    fn draw(&self) {
        print!("\x1b[2J\x1b[H");
        println!("============================ SNAKE ============================");
        println!("  score: {:<4}  length: {:<3}  (W/A/S/D or arrows, Q quit)", self.score, self.len);

        // 上边框
        print!("+");
        for _ in 0..W {
            print!("-");
        }
        println!("+");

        for y in 0..H {
            print!("|");
            for x in 0..W {
                let ch = if (x, y) == self.body[0] {
                    '@' // 蛇头
                } else if self.body[..self.len].contains(&(x, y)) {
                    'o' // 蛇身
                } else if (x, y) == self.food {
                    '*' // 食物
                } else {
                    ' '
                };
                print!("{}", ch);
            }
            println!("|");
        }

        // 下边框
        print!("+");
        for _ in 0..W {
            print!("-");
        }
        println!("+");
    }
}

/// 把方向键（ESC [ A/B/C/D）转换成 WASD，方便统一处理。
///
/// QEMU 的串口会把终端方向键原样转发，这里做一个最小的序列识别。
fn normalize(buf: &[u8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut n = 0;
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == 0x1b && i + 2 < buf.len() && buf[i + 1] == b'[' {
            out[n] = match buf[i + 2] {
                b'A' => b'w',
                b'B' => b's',
                b'C' => b'd',
                b'D' => b'a',
                _ => 0,
            };
            i += 3;
        } else {
            out[n] = buf[i];
            i += 1;
        }
        n += 1;
    }
    out
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let mut game = Game::new();
    game.draw();

    let mut last_tick = get_time();
    loop {
        // 1) 非阻塞读按键：没有按键时 read 返回 0，不会卡住游戏
        let mut raw = [0u8; 16];
        let n = read(STDIN, &raw) as usize;
        if n > 0 {
            let keys = normalize(&raw[..n]);
            for &k in &keys[..n] {
                if k == 0 {
                    continue;
                }
                if !game.handle_key(k) {
                    println!("\nquit. final score = {}", game.score);
                    return 0;
                }
            }
        }

        // 2) 到时间就前进一步并重绘
        let now = get_time();
        if now - last_tick >= TICK_MS {
            last_tick = now;
            if !game.step() {
                game.draw();
                println!("\n*** Game Over *** final score = {}", game.score);
                return 0;
            }
            game.draw();
        } else {
            // 没到下一帧：让出 CPU，避免空转，同时让其它任务/中断有机会运行
            sleep(5);
        }
    }
}
