#![no_std]
#![no_main]

//! 用户态打砖块游戏（Breakout）。
//!
//! 功能：
//! - 球与挡板、墙壁、砖块的碰撞反弹；
//! - 击碎砖块计分，砖块全部消除即获胜，掉球扣命；
//! - 按 `S` 将当前进度保存到文件 `brick.save`，按 `L` 从该文件恢复；
//! - 按 `N` 重新开始，按 `Q` 退出。
//!
//! 输入通过内核扩展的非阻塞轮询系统调用获取，因此游戏主循环不会被
//! 传统的阻塞式 `read(STDIN)` 卡住。

extern crate alloc;

use alloc::vec::Vec;
use user_lib::{native, close, open, read, sleep, write, OpenFlags, SyscallId, STDOUT};

// ─── 内核扩展系统调用 ───

/// 与内核 `impls::SYSCALL_CONSOLE_POLL` 约定一致的非阻塞控制台轮询调用号。
const SYS_CONSOLE_POLL: usize = 0x1234;

/// 非阻塞读取一个控制台字符；没有输入时返回 `None`。
fn poll_key() -> Option<u8> {
    let mut ch = 0u8;
    // SAFETY: 传入的是有效的栈上单字节缓冲区指针，系统调用只会写入 1 个字节。
    let ret = unsafe {
        native::syscall2(
            SyscallId(SYS_CONSOLE_POLL),
            &mut ch as *mut u8 as usize,
            0,
        )
    };
    if ret > 0 { Some(ch) } else { None }
}

// ─── 游戏参数 ───

/// 游戏区域宽度（字符格）
const W: i32 = 40;
/// 游戏区域高度（字符格）
const H: i32 = 18;
/// 位置/速度使用的定点缩放：1 格 = 1000
const SCALE: i32 = 1000;
/// 挡板宽度（格）
const PADDLE_W: i32 = 6;
/// 每次按键移动挡板的距离
const PADDLE_STEP: i32 = 2 * SCALE;
/// 球速（定点单位/帧）
const BALL_SPEED: i32 = 700;
/// 砖块行数
const BRICK_ROWS: usize = 4;
/// 砖块列数
const BRICK_COLS: usize = 10;
/// 砖块宽度（格）
const BRICK_W: i32 = 4;
/// 砖块起始行
const BRICK_ROW0: i32 = 1;
/// 挡板所在行
const PADDLE_ROW: i32 = H - 1;
/// 帧间隔（毫秒）
const FRAME_MS: usize = 60;
/// 存档文件名（必须以 '\0' 结尾，内核按 C 字符串读取）
const SAVE_PATH: &str = "brick.save\0";
/// 存档魔数 "BRIC"
const SAVE_MAGIC: u32 = 0x4252_4943;
/// 存档版本
const SAVE_VERSION: u32 = 1;

/// 游戏阶段
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Playing,
    Won,
    Lost,
}

/// 游戏全部可变状态
struct Game {
    paddle_x: i32,
    ball_x: i32,
    ball_y: i32,
    vx: i32,
    vy: i32,
    serving: bool,
    score: u32,
    lives: i32,
    bricks: [[bool; BRICK_COLS]; BRICK_ROWS],
    phase: Phase,
    msg: &'static str,
    quit: bool,
}

impl Game {
    fn new() -> Self {
        let mut game = Self {
            paddle_x: ((W - PADDLE_W) * SCALE) / 2,
            ball_x: 0,
            ball_y: 0,
            vx: 0,
            vy: 0,
            serving: true,
            score: 0,
            lives: 3,
            bricks: [[true; BRICK_COLS]; BRICK_ROWS],
            phase: Phase::Playing,
            msg: "Press SPACE to launch",
            quit: false,
        };
        game.sync_ball();
        game
    }

    /// 发球前让球停在挡板中央上方
    fn sync_ball(&mut self) {
        self.ball_x = self.paddle_x + (PADDLE_W * SCALE) / 2;
        self.ball_y = (PADDLE_ROW - 1) * SCALE;
    }

    fn bricks_left(&self) -> usize {
        let mut n = 0;
        for row in self.bricks.iter() {
            for &b in row.iter() {
                if b {
                    n += 1;
                }
            }
        }
        n
    }

    fn move_paddle(&mut self, dir: i32) {
        self.paddle_x =
            (self.paddle_x + dir * PADDLE_STEP).clamp(0, (W - PADDLE_W) * SCALE);
        if self.serving {
            self.sync_ball();
        }
    }

    fn launch(&mut self) {
        if self.serving && self.phase == Phase::Playing {
            self.serving = false;
            self.vx = BALL_SPEED / 2;
            self.vy = -BALL_SPEED;
            self.msg = "";
        }
    }

    /// 推进一帧物理更新
    fn tick(&mut self) {
        if self.phase != Phase::Playing {
            return;
        }
        if self.serving {
            self.sync_ball();
            return;
        }

        let old_cell_x = self.ball_x.div_euclid(SCALE);
        let old_cell_y = self.ball_y.div_euclid(SCALE);

        self.ball_x += self.vx;
        self.ball_y += self.vy;

        // 左右墙与上墙反弹
        if self.ball_x < 0 {
            self.ball_x = 0;
            self.vx = self.vx.abs();
        }
        let max_x = (W - 1) * SCALE;
        if self.ball_x > max_x {
            self.ball_x = max_x;
            self.vx = -self.vx.abs();
        }
        if self.ball_y < 0 {
            self.ball_y = 0;
            self.vy = self.vy.abs();
        }

        // 砖块碰撞：击碎砖块并计分
        let cell_x = self.ball_x.div_euclid(SCALE);
        let cell_y = self.ball_y.div_euclid(SCALE);
        if (BRICK_ROW0..BRICK_ROW0 + BRICK_ROWS as i32).contains(&cell_y) {
            let row = (cell_y - BRICK_ROW0) as usize;
            let col = (cell_x / BRICK_W) as usize;
            if col < BRICK_COLS && self.bricks[row][col] {
                self.bricks[row][col] = false;
                self.score += 10;
                // 用上一帧的位置判断从哪个方向撞入
                if old_cell_y != cell_y {
                    self.vy = -self.vy;
                } else if old_cell_x != cell_x {
                    self.vx = -self.vx;
                } else {
                    self.vy = -self.vy;
                }
                if self.bricks_left() == 0 {
                    self.phase = Phase::Won;
                    self.msg = "You win! Press N to restart";
                } else {
                    self.msg = "";
                }
            }
        }

        // 挡板碰撞：根据击中位置调整水平速度
        if self.vy > 0 && self.ball_y.div_euclid(SCALE) == PADDLE_ROW {
            let bx = self.ball_x.div_euclid(SCALE);
            let px = self.paddle_x.div_euclid(SCALE);
            if bx >= px && bx < px + PADDLE_W {
                self.ball_y = PADDLE_ROW * SCALE;
                self.vy = -BALL_SPEED;
                let center = self.paddle_x + (PADDLE_W * SCALE) / 2;
                let half = (PADDLE_W * SCALE) / 2;
                let mut rel = (self.ball_x - center) * 800 / half;
                if rel.abs() < 200 {
                    rel = if rel < 0 { -200 } else { 200 };
                }
                self.vx = rel;
            }
        }

        // 掉出底部：扣命或结束
        if self.ball_y > PADDLE_ROW * SCALE {
            self.lives -= 1;
            if self.lives <= 0 {
                self.lives = 0;
                self.phase = Phase::Lost;
                self.msg = "Game over! Press N to restart";
            } else {
                self.serving = true;
                self.msg = "Ball lost! Press SPACE";
                self.sync_ball();
            }
        }
    }
}

// ─── 存档结构 ───

/// 写入 `brick.save` 的固定布局存档
#[repr(C)]
struct SaveState {
    magic: u32,
    version: u32,
    score: u32,
    lives: i32,
    paddle_x: i32,
    ball_x: i32,
    ball_y: i32,
    vx: i32,
    vy: i32,
    serving: u8,
    phase: u8,
    pad: [u8; 2],
    bricks: [u8; BRICK_ROWS * BRICK_COLS],
}

impl SaveState {
    fn empty() -> Self {
        Self {
            magic: SAVE_MAGIC,
            version: SAVE_VERSION,
            score: 0,
            lives: 0,
            paddle_x: 0,
            ball_x: 0,
            ball_y: 0,
            vx: 0,
            vy: 0,
            serving: 0,
            phase: 0,
            pad: [0; 2],
            bricks: [0; BRICK_ROWS * BRICK_COLS],
        }
    }
}

/// 将当前游戏进度写入文件
fn save_game(game: &Game) -> bool {
    let mut st = SaveState::empty();
    st.score = game.score;
    st.lives = game.lives;
    st.paddle_x = game.paddle_x;
    st.ball_x = game.ball_x;
    st.ball_y = game.ball_y;
    st.vx = game.vx;
    st.vy = game.vy;
    st.serving = game.serving as u8;
    st.phase = match game.phase {
        Phase::Playing => 0,
        Phase::Won => 1,
        Phase::Lost => 2,
    };
    let mut i = 0;
    for row in game.bricks.iter() {
        for &b in row.iter() {
            st.bricks[i] = b as u8;
            i += 1;
        }
    }

    let fd = open(SAVE_PATH, OpenFlags::CREATE | OpenFlags::WRONLY);
    if fd < 0 {
        return false;
    }
    let fd = fd as usize;
    let len = core::mem::size_of::<SaveState>();
    // SAFETY: `SaveState` 是纯 POD 结构，按字节视图读取其完整大小是合法且连续的。
    let bytes = unsafe { core::slice::from_raw_parts(&st as *const SaveState as *const u8, len) };
    let written = write(fd, bytes);
    close(fd);
    written == len as isize
}

/// 从文件恢复游戏进度
fn load_game(game: &mut Game) -> bool {
    let fd = open(SAVE_PATH, OpenFlags::RDONLY);
    if fd < 0 {
        return false;
    }
    let fd = fd as usize;
    let mut st = SaveState::empty();
    let len = core::mem::size_of::<SaveState>();
    // SAFETY: 缓冲区为 `SaveState` 的完整字节视图，且位于物理连续的栈上。
    let bytes =
        unsafe { core::slice::from_raw_parts_mut(&mut st as *mut SaveState as *mut u8, len) };
    let n = read(fd, bytes);
    close(fd);
    if n != len as isize || st.magic != SAVE_MAGIC || st.version != SAVE_VERSION {
        return false;
    }

    let phase = match st.phase {
        0 => Phase::Playing,
        1 => Phase::Won,
        2 => Phase::Lost,
        _ => return false,
    };
    if st.lives <= 0 {
        return false;
    }

    game.score = st.score;
    game.lives = st.lives;
    game.paddle_x = st.paddle_x.clamp(0, (W - PADDLE_W) * SCALE);
    game.ball_x = st.ball_x.clamp(0, (W - 1) * SCALE);
    game.ball_y = st.ball_y.clamp(0, (PADDLE_ROW + 1) * SCALE);
    game.vx = st.vx;
    game.vy = st.vy;
    game.serving = st.serving != 0;
    game.phase = phase;
    let mut i = 0;
    for row in game.bricks.iter_mut() {
        for b in row.iter_mut() {
            *b = st.bricks[i] != 0;
            i += 1;
        }
    }
    game.msg = "Loaded!";
    game.quit = false;
    true
}

// ─── 渲染 ───

fn push_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

fn push_u32(out: &mut Vec<u8>, mut n: u32) {
    if n == 0 {
        out.push(b'0');
        return;
    }
    let mut tmp = [0u8; 10];
    let mut i = 0;
    while n > 0 {
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
        i += 1;
    }
    while i > 0 {
        i -= 1;
        out.push(tmp[i]);
    }
}

/// 计算指定格子的显示字符
fn cell_char(game: &Game, x: i32, y: i32) -> u8 {
    if x == game.ball_x.div_euclid(SCALE) && y == game.ball_y.div_euclid(SCALE) {
        return b'o';
    }
    let px = game.paddle_x.div_euclid(SCALE);
    if y == PADDLE_ROW && x >= px && x < px + PADDLE_W {
        return b'=';
    }
    if (BRICK_ROW0..BRICK_ROW0 + BRICK_ROWS as i32).contains(&y) {
        let row = (y - BRICK_ROW0) as usize;
        let col = (x / BRICK_W) as usize;
        if col < BRICK_COLS && game.bricks[row][col] {
            return b'#';
        }
    }
    b' '
}

/// 生成整帧输出（ANSI 光标归位 + 每行清行）
fn render(game: &Game, out: &mut Vec<u8>) {
    out.clear();
    push_str(out, "\x1b[H");
    push_str(out, "Score: ");
    push_u32(out, game.score);
    push_str(out, "  Lives: ");
    push_u32(out, game.lives.max(0) as u32);
    push_str(out, "  Bricks: ");
    push_u32(out, game.bricks_left() as u32);
    push_str(out, "\x1b[K\r\n");
    for y in 0..H {
        for x in 0..W {
            out.push(cell_char(game, x, y));
        }
        push_str(out, "\x1b[K\r\n");
    }
    push_str(
        out,
        "[A/D] or arrows: move  [SPACE]: launch  [S]: save  [L]: load  [N]: new  [Q]: quit\x1b[K\r\n",
    );
    push_str(out, game.msg);
    push_str(out, "\x1b[K");
}

// ─── 输入 ───

/// 处理一个按键，返回新的 ESC 序列状态
fn handle_key(game: &mut Game, ch: u8, esc: u8) -> u8 {
    // 方向键（ESC [ A/B/C/D）状态机
    match (esc, ch) {
        (0, 0x1b) => return 1,
        (1, b'[') => return 2,
        (2, b'D') => {
            game.move_paddle(-1);
            return 0;
        }
        (2, b'C') => {
            game.move_paddle(1);
            return 0;
        }
        (2, b'A') => {
            game.launch();
            return 0;
        }
        _ => {}
    }

    match ch {
        b'a' | b'A' => game.move_paddle(-1),
        b'd' | b'D' => game.move_paddle(1),
        b' ' => game.launch(),
        b's' | b'S' => {
            game.msg = if save_game(game) {
                "Progress saved to brick.save"
            } else {
                "Save failed"
            };
        }
        b'l' | b'L' => {
            game.msg = if load_game(game) {
                "Progress loaded from brick.save"
            } else {
                "No valid save file"
            };
        }
        b'n' | b'N' => {
            *game = Game::new();
            game.msg = "New game started";
        }
        b'q' | b'Q' => game.quit = true,
        _ => {}
    }
    0
}

// ─── 主函数 ───

#[unsafe(no_mangle)]
pub extern "C" fn main() -> i32 {
    let mut game = Game::new();
    // 复用同一块帧缓冲区，避免每帧重新分配
    let mut frame: Vec<u8> = Vec::with_capacity(2048);
    let mut esc = 0u8;

    // 清屏并隐藏光标
    write(STDOUT, b"\x1b[2J\x1b[?25l");

    loop {
        // 每帧最多处理若干个按键，避免输入洪峰影响渲染
        let mut handled = 0;
        while handled < 64 {
            match poll_key() {
                Some(ch) => {
                    esc = handle_key(&mut game, ch, esc);
                    handled += 1;
                }
                None => break,
            }
        }
        if game.quit {
            break;
        }

        game.tick();
        render(&game, &mut frame);
        write(STDOUT, &frame);
        sleep(FRAME_MS);
    }

    // 恢复光标并清屏
    write(STDOUT, b"\x1b[?25h\x1b[2J\x1b[H\x1b[0m");
    0
}
