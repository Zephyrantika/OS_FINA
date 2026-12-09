//! 选做任务：用多个批处理用户程序逐块渲染七巧板组成的 “O” 和 “S”。
//!
//! 每个用户程序（`tangram_00` … `tangram_12`）对应一次批处理批次，负责在画布上
//! 多放置一块七巧板。第 k 个程序会把前 k+1 块板完整地重绘一遍，因此在内核按顺序
//! 执行这些程序时，终端上就能看到图案被逐块拼出来的过程。
//!
//! 几何数据直接取自教程配套演示图（`ch1-tangram.png`）中 7 块板拼成的
//! “O”与“S”的顶点坐标，坐标系为图片像素坐标：x 向右、y 向下。

use crate::{println, write, STDOUT};

/// 画布宽度（字符列数）。
pub const COLS: usize = 80;
/// 画布高度（字符行数）。字符高宽比约为 2:1，故行数为宽度的约 0.35。
pub const ROWS: usize = 28;
/// 批次总数：O 图案 6 块 + S 图案 7 块。
pub const FRAMES: usize = 13;

/// 演示图的有效绘图区域（像素坐标），用于把画布映射到图案上。
const IMG_X0: i32 = 100;
const IMG_Y0: i32 = 100;
const IMG_W: i32 = 1512;
const IMG_H: i32 = 1050;

/// 一块七巧板：绘制字符、名称和顶点（图片像素坐标）。
struct Piece {
    ch: u8,
    name: &'static str,
    verts: &'static [(i32, i32)],
}

/// 13 块板按批次顺序排列：前 6 块拼 “O”，后 7 块拼 “S”。
static PIECES: [Piece; FRAMES] = [
    Piece {
        ch: b'1',
        name: "O: red small triangle",
        verts: &[(108, 144), (308, 144), (108, 344)],
    },
    Piece {
        ch: b'2',
        name: "O: yellow parallelogram",
        verts: &[(308, 144), (308, 544), (108, 744), (108, 344)],
    },
    Piece {
        ch: b'3',
        name: "O: magenta large triangle",
        verts: &[(308, 144), (708, 144), (708, 544)],
    },
    Piece {
        ch: b'4',
        name: "O: blue parallelogram",
        verts: &[(508, 344), (708, 544), (708, 944), (508, 744)],
    },
    Piece {
        ch: b'5',
        name: "O: green square",
        verts: &[(508, 744), (708, 944), (508, 1144), (308, 944)],
    },
    Piece {
        ch: b'6',
        name: "O: cyan large triangle",
        verts: &[(108, 744), (508, 1144), (108, 1144)],
    },
    Piece {
        ch: b'a',
        name: "S: magenta top piece",
        verts: &[(1408, 104), (1608, 104), (1608, 224), (1408, 344)],
    },
    Piece {
        ch: b'b',
        name: "S: cyan triangle",
        verts: &[(1208, 144), (1208, 544), (1008, 344)],
    },
    Piece {
        ch: b'c',
        name: "S: blue top triangle",
        verts: &[(1210, 144), (1408, 144), (1408, 344)],
    },
    Piece {
        ch: b'd',
        name: "S: green square",
        verts: &[(1208, 544), (1408, 544), (1408, 744), (1208, 744)],
    },
    Piece {
        ch: b'e',
        name: "S: magenta right triangle",
        verts: &[(1408, 544), (1608, 744), (1408, 944)],
    },
    Piece {
        ch: b'f',
        name: "S: orange parallelogram",
        verts: &[(1008, 944), (1208, 944), (1308, 1144), (1108, 1144)],
    },
    Piece {
        ch: b'g',
        name: "S: blue bottom triangle",
        verts: &[(1208, 944), (1408, 944), (1308, 1144)],
    },
];

/// 判断点 `(x, y)` 是否在多边形内部（射线法，适用于任意简单多边形）。
fn contains(verts: &[(i32, i32)], x: i32, y: i32) -> bool {
    let mut inside = false;
    let n = verts.len();
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = verts[i];
        let (xj, yj) = verts[j];
        if (yi > y) != (yj > y) {
            // 交点横坐标与 x 比较；用 i64 避免乘法溢出。
            let cross = (x - xi) as i64 * (yj - yi) as i64;
            let edge = (xj - xi) as i64 * (y - yi) as i64;
            if (yj > yi && cross < edge) || (yj < yi && cross > edge) {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// 渲染第 `frame` 个批次（0 基）：画出前 `frame + 1` 块板。
pub fn render(frame: usize) {
    let frame = if frame >= FRAMES { FRAMES - 1 } else { frame };
    let placed = frame + 1;
    let piece = &PIECES[frame];

    println!(
        "[tangram] batch {}/{}: place '{}' ({})",
        placed,
        FRAMES,
        piece.ch as char,
        piece.name
    );

    // 每个字符单元的中心点映射回图片坐标（整数运算，避免浮点）。
    let mut row = [b' '; COLS];

    for r in 0..ROWS {
        let py = IMG_Y0 + ((2 * r as i32 + 1) * IMG_H) / (2 * ROWS as i32);
        for c in 0..COLS {
            let px = IMG_X0 + ((2 * c as i32 + 1) * IMG_W) / (2 * COLS as i32);
            let mut ch = b' ';
            for (i, p) in PIECES.iter().enumerate() {
                if i > frame {
                    break;
                }
                if contains(p.verts, px, py) {
                    ch = p.ch;
                    break;
                }
            }
            row[c] = ch;
        }
        // 一行一次性 write 出去，减少系统调用次数。
        write(STDOUT, &row);
        write(STDOUT, b"\n");
    }
    println!();
}
