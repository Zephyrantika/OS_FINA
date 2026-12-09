//! 练习六：用户态单人俄罗斯方块
//!
//! 键盘操作（QEMU `-nographic` 下直接按键）：
//! - `a` / `d`：左右移动
//! - `w`：顺时针旋转（带简单的贴墙修正）
//! - `s`：加速下落一格
//! - 空格：硬降（直接落底并锁定）
//! - `q`：退出
//!
//! 依赖本章新增的 `read` 系统调用：它以**非阻塞**方式返回控制台输入
//! （无输入时返回 -2），因此游戏可以在等待按键的同时按时间自动下落。

#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use core::fmt::Write as _;
use user_lib::{get_time, read, sched_yield, sleep, write, STDIN, STDOUT};

/// 棋盘宽度（列）
const W: usize = 10;
/// 棋盘高度（行）
const H: usize = 20;

/// 七种方块在 4x4 网格中的初始形状。
///
/// 每个形状用 16 bit 表示：第 y 行占 `y * 4` 开始的 4 bit，
/// bit0 表示该行最左列。
const SHAPES: [u16; 7] = [
    0x0F00, // I
    0x3300, // O
    0x2700, // T
    0x1700, // J
    0x4700, // L
    0x6300, // S
    0x3600, // Z
];

/// 方块名字，用于显示“下一个”
const NAMES: [u8; 7] = [b'I', b'O', b'T', b'J', b'L', b'S', b'Z'];

/// 消去 1/2/3/4 行的基础得分（再乘以当前等级）
const LINE_SCORE: [u32; 5] = [0, 100, 300, 500, 800];

/// 4x4 位图顺时针旋转 90 度。
fn rotate(mask: u16) -> u16 {
    let mut out = 0u16;
    let mut y = 0;
    while y < 4 {
        let mut x = 0;
        while x < 4 {
            if mask & (1 << (y * 4 + x)) != 0 {
                // 原坐标 (x, y) 旋转后到 (3 - y, x)
                out |= 1 << (x * 4 + (3 - y));
            }
            x += 1;
        }
        y += 1;
    }
    out
}

/// 取某个方块在某个旋转状态下的 4x4 位图。
fn shape_mask(piece: u8, rot: u8) -> u16 {
    let mut mask = SHAPES[piece as usize];
    let mut i = 0;
    while i < rot {
        mask = rotate(mask);
        i += 1;
    }
    mask
}

/// 一行字符缓冲，攒满一行后一次性 `write`，减少系统调用次数。
struct Buf {
    b: [u8; 192],
    n: usize,
}

impl Buf {
    fn new() -> Self {
        Self { b: [0; 192], n: 0 }
    }

    fn s(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let room = self.b.len() - self.n;
        let len = bytes.len().min(room);
        self.b[self.n..self.n + len].copy_from_slice(&bytes[..len]);
        self.n += len;
    }

    fn byte(&mut self, c: u8) {
        if self.n < self.b.len() {
            self.b[self.n] = c;
            self.n += 1;
        }
    }

    /// 输出一个格子：空为两个空格，方块用对应颜色作为背景。
    fn cell(&mut self, v: u8) {
        if v == 0 {
            self.s("  ");
        } else {
            // 背景色 41..47 对应方块编号 1..7
            self.s("\x1b[4");
            self.byte(b'0' + v);
            self.s("m  \x1b[0m");
        }
    }

    fn flush(&self) {
        write(STDOUT, &self.b[..self.n]);
    }
}

impl core::fmt::Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.s(s);
        Ok(())
    }
}

/// 游戏状态
struct Game {
    board: [[u8; W]; H],
    piece: u8,
    rot: u8,
    x: i32,
    y: i32,
    next: u8,
    score: u32,
    lines: u32,
    level: u32,
    rng: u64,
    /// 当前等级下自动下落的间隔（毫秒）
    drop_ms: u64,
}

impl Game {
    fn new(seed: u64) -> Self {
        let mut game = Self {
            board: [[0; W]; H],
            piece: 0,
            rot: 0,
            x: 3,
            y: 0,
            next: 0,
            score: 0,
            lines: 0,
            level: 1,
            rng: seed | 1,
            drop_ms: 600,
        };
        let piece = game.rand_piece();
        let next = game.rand_piece();
        game.piece = piece;
        game.next = next;
        game
    }

    /// 线性同余随机数（够用即可）
    fn rand(&mut self) -> u32 {
        self.rng = self
            .rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.rng >> 33) as u32
    }

    fn rand_piece(&mut self) -> u8 {
        (self.rand() % 7) as u8
    }

    /// 判断方块放在 (px, py) 时是否与墙壁/地面/已落方块冲突。
    fn collides_at(&self, piece: u8, rot: u8, px: i32, py: i32) -> bool {
        let mask = shape_mask(piece, rot);
        let mut cy = 0;
        while cy < 4 {
            let mut cx = 0;
            while cx < 4 {
                if mask & (1 << (cy * 4 + cx)) != 0 {
                    let x = px + cx as i32;
                    let y = py + cy as i32;
                    if x < 0 || x >= W as i32 || y >= H as i32 {
                        return true;
                    }
                    if y >= 0 && self.board[y as usize][x as usize] != 0 {
                        return true;
                    }
                }
                cx += 1;
            }
            cy += 1;
        }
        false
    }

    /// 尝试平移；成功返回 true。
    fn try_move(&mut self, dx: i32, dy: i32) -> bool {
        let nx = self.x + dx;
        let ny = self.y + dy;
        if self.collides_at(self.piece, self.rot, nx, ny) {
            false
        } else {
            self.x = nx;
            self.y = ny;
            true
        }
    }

    /// 尝试顺时针旋转，失败时尝试简单的左右贴墙修正。
    fn rotate_piece(&mut self) -> bool {
        let nr = (self.rot + 1) % 4;
        for kick in [0i32, -1, 1, -2, 2] {
            if !self.collides_at(self.piece, nr, self.x + kick, self.y) {
                self.rot = nr;
                self.x += kick;
                return true;
            }
        }
        false
    }

    /// 把当前方块固定到棋盘上。
    fn merge(&mut self) {
        let mask = shape_mask(self.piece, self.rot);
        let mut cy = 0;
        while cy < 4 {
            let mut cx = 0;
            while cx < 4 {
                if mask & (1 << (cy * 4 + cx)) != 0 {
                    let x = self.x + cx as i32;
                    let y = self.y + cy as i32;
                    if y >= 0 && y < H as i32 && x >= 0 && x < W as i32 {
                        self.board[y as usize][x as usize] = self.piece + 1;
                    }
                }
                cx += 1;
            }
            cy += 1;
        }
    }

    /// 消除所有满行，返回消除的行数。
    fn clear_lines(&mut self) -> usize {
        let mut cleared = 0;
        let mut y = H;
        while y > 0 {
            y -= 1;
            if self.board[y].iter().all(|&v| v != 0) {
                let mut row = y;
                while row > 0 {
                    self.board[row] = self.board[row - 1];
                    row -= 1;
                }
                self.board[0] = [0; W];
                cleared += 1;
                // 上面一行已下移到当前行，需要重新检查
                y += 1;
            }
        }
        cleared
    }

    /// 生成下一个方块；若出生点就被占用则返回 false（游戏结束）。
    fn spawn(&mut self) -> bool {
        self.piece = self.next;
        self.rot = 0;
        self.x = 3;
        self.y = 0;
        let next = self.rand_piece();
        self.next = next;
        !self.collides_at(self.piece, self.rot, self.x, self.y)
    }

    /// 下落一格；无法下落时锁定、消行、计分并生成新方块。
    ///
    /// 返回 false 表示游戏结束。
    fn step(&mut self) -> bool {
        if self.try_move(0, 1) {
            return true;
        }
        self.merge();
        let n = self.clear_lines();
        if n > 0 {
            self.score += LINE_SCORE[n] * self.level;
            self.lines += n as u32;
            self.level = 1 + self.lines / 10;
            // 每升一级加速 60ms，最快 100ms 一格
            self.drop_ms = 600u64
                .saturating_sub((self.level as u64 - 1) * 60)
                .max(100);
        }
        self.spawn()
    }

    /// 把当前方块叠加到棋盘副本上，用于显示。
    fn stamp(&self, view: &mut [[u8; W]; H]) {
        let mask = shape_mask(self.piece, self.rot);
        let mut cy = 0;
        while cy < 4 {
            let mut cx = 0;
            while cx < 4 {
                if mask & (1 << (cy * 4 + cx)) != 0 {
                    let x = self.x + cx as i32;
                    let y = self.y + cy as i32;
                    if y >= 0 && y < H as i32 && x >= 0 && x < W as i32 {
                        view[y as usize][x as usize] = self.piece + 1;
                    }
                }
                cx += 1;
            }
            cy += 1;
        }
    }

    /// 整屏重绘：光标回到左上角，逐行覆盖。
    fn draw(&self) {
        write(STDOUT, b"\x1b[H");

        let mut view = self.board;
        self.stamp(&mut view);

        let mut buf = Buf::new();
        let _ = write!(
            buf,
            "\x1b[1;36mRUST RIS\x1b[0m  score:{:06}  lines:{:02}  level:{}  next:{}",
            self.score,
            self.lines,
            self.level,
            NAMES[self.next as usize] as char
        );
        buf.s("\x1b[K\r\n");
        buf.flush();

        let mut buf = Buf::new();
        buf.s("+--------------------+");
        buf.s("\x1b[K\r\n");
        buf.flush();

        let mut y = 0;
        while y < H {
            let mut buf = Buf::new();
            buf.s("|");
            let mut x = 0;
            while x < W {
                buf.cell(view[y][x]);
                x += 1;
            }
            buf.s("|");
            buf.s("\x1b[K\r\n");
            buf.flush();
            y += 1;
        }

        let mut buf = Buf::new();
        buf.s("+--------------------+");
        buf.s("\x1b[K\r\n");
        buf.flush();

        let mut buf = Buf::new();
        buf.s("a/d:move  w:rotate  s:down  space:drop  q:quit");
        buf.s("\x1b[K");
        buf.flush();
    }
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    // 用当前时间做随机种子；不同时刻运行会得到不同的方块序列
    let seed = (get_time() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut game = Game::new(seed);

    // 进入备用屏幕、清屏、隐藏光标
    write(STDOUT, b"\x1b[?1049h\x1b[2J\x1b[?25l\x1b[H");
    game.draw();

    let mut last_drop = get_time() as u64;
    let mut dirty = false;
    let mut quit = false;

    loop {
        // 非阻塞读取：没有按键时返回 -2，不会卡住下落计时
        let mut c = [0u8; 1];
        if read(STDIN, &mut c) == 1 {
            match c[0] {
                b'a' | b'A' => {
                    dirty |= game.try_move(-1, 0);
                }
                b'd' | b'D' => {
                    dirty |= game.try_move(1, 0);
                }
                b'w' | b'W' => {
                    dirty |= game.rotate_piece();
                }
                b's' | b'S' => {
                    if game.step() {
                        last_drop = get_time() as u64;
                        dirty = true;
                    } else {
                        break;
                    }
                }
                b' ' => {
                    while game.try_move(0, 1) {}
                    if game.step() {
                        last_drop = get_time() as u64;
                        dirty = true;
                    } else {
                        break;
                    }
                }
                b'q' | b'Q' => {
                    quit = true;
                    break;
                }
                _ => {}
            }
        }

        let now = get_time() as u64;
        if now.saturating_sub(last_drop) >= game.drop_ms {
            last_drop = now;
            if game.step() {
                dirty = true;
            } else {
                break;
            }
        }

        if dirty {
            game.draw();
            dirty = false;
        }

        // 让出 CPU，避免空转影响系统中的其他进程
        sched_yield();
    }

    // 显示光标
    write(STDOUT, b"\x1b[?25h");

    if quit {
        write(STDOUT, b"\x1b[?1049l");
        print!("\r\nBye! score = {}  lines = {}\r\n", game.score, game.lines);
    } else {
        game.draw();
        print!(
            "\r\nGAME OVER  score = {}  lines = {}\r\n",
            game.score, game.lines
        );
        sleep(1500);
        write(STDOUT, b"\x1b[?1049l");
        print!(
            "GAME OVER  score = {}  lines = {}\r\n",
            game.score, game.lines
        );
    }
    0
}
