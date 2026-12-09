//! 七巧板图形的数据描述与多边形光栅化。
//!
//! 本模块用数组描述两块七巧板图案：
//!
//! - `O_PIECES`：由 6 块图元围成的空心矩形（字母 O）；
//! - `S_PIECES`：由 7 块图元拼成的折线形（字母 S）。
//!
//! 每个图元由一组顶点和一个颜色组成。顶点使用“设计坐标”（与参考图一致），
//! 绘制前统一缩放到实际帧缓冲尺寸。所有图元都是凸多边形，因此可以用简单的
//! 扫描线算法填充。

use crate::gpu;

/// 设计坐标系的宽度：从 O 的左边缘到 S 的右边缘。
const DESIGN_WIDTH: i32 = 1608 - 108;
/// 设计坐标系的高度。
const DESIGN_HEIGHT: i32 = 1145 - 104;
/// 设计坐标系原点（最小 x、y）。
const DESIGN_X0: i32 = 108;
const DESIGN_Y0: i32 = 104;
/// 缩放比例的分母（比例以百分比表示）。
const SCALE_DEN: i32 = 100;

// 参考图中使用的七种颜色（像素格式为 0x00RRGGBB）。
const RED: u32 = 0x00c8_140a;
const YELLOW: u32 = 0x00ff_d20a;
const MAGENTA: u32 = 0x00f0_50dc;
const BLUE: u32 = 0x003c_1ef0;
const CYAN: u32 = 0x000a_c8f5;
const GREEN: u32 = 0x0064_f028;
const ORANGE: u32 = 0x00ff_8c00;
const WHITE: u32 = 0x00ff_ffff;

/// 一个七巧板图元：顶点数组 + 颜色。
struct Piece {
    /// 设计坐标系中的顶点，按顺/逆时针顺序排列。
    vertices: &'static [(i32, i32)],
    /// 填充颜色。
    color: u32,
}

/// 字母 O：空心矩形，由 6 块图元围成。
const O_PIECES: &[Piece] = &[
    // 左上角红色三角形
    Piece {
        vertices: &[(108, 144), (308, 144), (108, 344)],
        color: RED,
    },
    // 左侧黄色平行四边形
    Piece {
        vertices: &[(108, 344), (308, 144), (308, 544), (108, 744)],
        color: YELLOW,
    },
    // 右上角品红色大三角形
    Piece {
        vertices: &[(308, 144), (708, 144), (708, 544)],
        color: MAGENTA,
    },
    // 右侧蓝色平行四边形
    Piece {
        vertices: &[(508, 344), (708, 544), (708, 944), (508, 744)],
        color: BLUE,
    },
    // 左下角青色大三角形
    Piece {
        vertices: &[(108, 744), (508, 1144), (108, 1144)],
        color: CYAN,
    },
    // 底部绿色菱形（旋转 45° 的正方形）
    Piece {
        vertices: &[(308, 944), (508, 744), (708, 944), (508, 1144)],
        color: GREEN,
    },
];

/// 字母 S：由 7 块图元拼成的折线形。
const S_PIECES: &[Piece] = &[
    // 右上角品红色梯形
    Piece {
        vertices: &[(1408, 104), (1608, 104), (1608, 225), (1408, 345)],
        color: MAGENTA,
    },
    // 上方蓝色小三角形
    Piece {
        vertices: &[(1210, 144), (1408, 144), (1408, 344)],
        color: BLUE,
    },
    // 左上角青色中三角形
    Piece {
        vertices: &[(1008, 344), (1208, 144), (1208, 544)],
        color: CYAN,
    },
    // 中部绿色正方形
    Piece {
        vertices: &[(1208, 544), (1408, 544), (1408, 744), (1208, 744)],
        color: GREEN,
    },
    // 右侧品红色中三角形
    Piece {
        vertices: &[(1408, 544), (1608, 744), (1408, 944)],
        color: MAGENTA,
    },
    // 左下角橙色平行四边形
    Piece {
        vertices: &[(1008, 944), (1208, 944), (1308, 1144), (1108, 1144)],
        color: ORANGE,
    },
    // 下方蓝色小三角形
    Piece {
        vertices: &[(1208, 944), (1408, 944), (1308, 1144)],
        color: BLUE,
    },
];

/// 设计坐标到屏幕坐标的仿射变换。
struct Transform {
    scale: i32,
    offset_x: i32,
    offset_y: i32,
}

impl Transform {
    /// 根据实际帧缓冲尺寸计算居中的缩放变换。
    fn new(width: u32, height: u32) -> Self {
        let width = width as i32;
        let height = height as i32;

        // 四周留出约 5% 的空白。
        let available_width = width * 9 / 10;
        let available_height = height * 9 / 10;

        // 取能同时放下整幅图案的最大整数百分比比例。
        let scale_x = available_width * SCALE_DEN / DESIGN_WIDTH;
        let scale_y = available_height * SCALE_DEN / DESIGN_HEIGHT;
        let scale = if scale_x < scale_y { scale_x } else { scale_y }.max(1);

        let content_width = DESIGN_WIDTH * scale / SCALE_DEN;
        let content_height = DESIGN_HEIGHT * scale / SCALE_DEN;

        Self {
            scale,
            offset_x: (width - content_width) / 2 - DESIGN_X0 * scale / SCALE_DEN,
            offset_y: (height - content_height) / 2 - DESIGN_Y0 * scale / SCALE_DEN,
        }
    }

    #[inline]
    fn map(&self, x: i32, y: i32) -> (i32, i32) {
        (
            self.offset_x + x * self.scale / SCALE_DEN,
            self.offset_y + y * self.scale / SCALE_DEN,
        )
    }
}

/// 在 GPU 帧缓冲中绘制字母 O 和 S。
pub fn draw(gpu: &gpu::Gpu) {
    let transform = Transform::new(gpu.width, gpu.height);

    // 白色背景，与参考图一致。
    gpu::clear(WHITE);

    for piece in O_PIECES {
        fill_polygon(piece, &transform, gpu.height);
    }
    for piece in S_PIECES {
        fill_polygon(piece, &transform, gpu.height);
    }

    crate::print("[tangram] O and S rendered\n");
}

/// 用扫描线算法填充一个凸多边形。
fn fill_polygon(piece: &Piece, transform: &Transform, height: u32) {
    let count = piece.vertices.len();
    let mut points = [(0i32, 0i32); 8];
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;

    for (index, &(x, y)) in piece.vertices.iter().enumerate() {
        let mapped = transform.map(x, y);
        points[index] = mapped;
        if mapped.1 < min_y {
            min_y = mapped.1;
        }
        if mapped.1 > max_y {
            max_y = mapped.1;
        }
    }

    let height = height as i32;
    let start_y = min_y.max(0);
    let end_y = max_y.min(height - 1);
    if start_y > end_y {
        return;
    }

    for y in start_y..=end_y {
        // 求扫描线与各条边的交点。
        let mut intersections = [0i32; 8];
        let mut intersection_count = 0usize;
        for index in 0..count {
            let (x1, y1) = points[index];
            let (x2, y2) = points[(index + 1) % count];
            // 半开区间判断，避免水平边和共享顶点被重复计算。
            if (y1 <= y && y < y2) || (y2 <= y && y < y1) {
                let x = x1 + (y - y1) * (x2 - x1) / (y2 - y1);
                intersections[intersection_count] = x;
                intersection_count += 1;
            }
        }

        // 插入排序，交点数量很少（最多 4 个）。
        for i in 1..intersection_count {
            let value = intersections[i];
            let mut j = i;
            while j > 0 && intersections[j - 1] > value {
                intersections[j] = intersections[j - 1];
                j -= 1;
            }
            intersections[j] = value;
        }

        // 成对填充；`fill_span` 两端都包含，可避免图元之间的 1 像素缝隙。
        let mut index = 0;
        while index + 1 < intersection_count {
            let left = intersections[index];
            let right = intersections[index + 1];
            if left != right {
                gpu::fill_span(y as usize, left, right, piece.color);
            }
            index += 2;
        }
    }
}
