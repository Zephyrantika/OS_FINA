//! 极简 virtio-gpu 驱动（MMIO 传输层 + 2D 控制队列）。
//!
//! 本模块只实现第一章七巧板演示所需的最小功能：
//!
//! 1. 扫描 QEMU `virt` 机器上的 virtio-mmio 槽位，找到 GPU 设备（DeviceID = 16）；
//! 2. 完成 virtio 设备初始化（状态位、特性协商、控制队列）；
//! 3. 通过控制队列发送 2D 命令：查询显示信息、创建 2D 资源、绑定显存、
//!    设置扫描输出、把像素刷新到屏幕。
//!
//! 队列、请求/响应缓冲区和帧缓冲都放在内核的静态内存中。由于本章没有开启
//! 分页（`satp = 0`），虚拟地址等于物理地址，可以直接把静态变量的地址写入
//! virtqueue 描述符。
//!
//! 参考：virtio 1.2 规范第 4 章（virtio-mmio）与第 5.7 章（GPU 设备）。

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

use tg_sbi::console_putchar;

// ---------------------------------------------------------------------------
// virtio-mmio 寄存器
// ---------------------------------------------------------------------------

/// virtio-mmio 设备的 MagicValue。
const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976;
/// virtio-gpu 的设备号。
const VIRTIO_ID_GPU: u32 = 16;
/// QEMU virt 机器的第一个 virtio-mmio 槽位地址。
const MMIO_BASE: usize = 0x1000_1000;
/// 每个 virtio-mmio 槽位的地址间隔。
const MMIO_STRIDE: usize = 0x1000;
/// QEMU virt 机器提供的 virtio-mmio 槽位数量。
const MMIO_SLOTS: usize = 8;

const REG_MAGIC: usize = 0x000;
const REG_VERSION: usize = 0x004;
const REG_DEVICE_ID: usize = 0x008;
const REG_DEVICE_FEATURES: usize = 0x010;
const REG_DEVICE_FEATURES_SEL: usize = 0x014;
const REG_DRIVER_FEATURES: usize = 0x020;
const REG_DRIVER_FEATURES_SEL: usize = 0x024;
const REG_GUEST_PAGE_SIZE: usize = 0x028;
const REG_QUEUE_SEL: usize = 0x030;
const REG_QUEUE_NUM_MAX: usize = 0x034;
const REG_QUEUE_NUM: usize = 0x038;
const REG_QUEUE_ALIGN: usize = 0x03c;
const REG_QUEUE_PFN: usize = 0x040;
const REG_QUEUE_READY: usize = 0x044;
const REG_QUEUE_NOTIFY: usize = 0x050;
const REG_QUEUE_DESC_LOW: usize = 0x080;
const REG_QUEUE_DESC_HIGH: usize = 0x084;
const REG_QUEUE_DRIVER_LOW: usize = 0x090;
const REG_QUEUE_DRIVER_HIGH: usize = 0x094;
const REG_QUEUE_DEVICE_LOW: usize = 0x0a0;
const REG_QUEUE_DEVICE_HIGH: usize = 0x0a4;
const REG_STATUS: usize = 0x070;

/// ACKNOWLEDGE：驱动已看到设备。
const STATUS_ACKNOWLEDGE: u32 = 1;
/// DRIVER：驱动知道如何操作设备。
const STATUS_DRIVER: u32 = 2;
/// FEATURES_OK：特性协商完成。
const STATUS_FEATURES_OK: u32 = 8;
/// DRIVER_OK：驱动准备就绪。
const STATUS_DRIVER_OK: u32 = 4;

// ---------------------------------------------------------------------------
// 控制队列
// ---------------------------------------------------------------------------

/// 控制队列长度，必须是 2 的幂。
const QUEUE_SIZE: usize = 8;
/// 描述符大小（字节）。
const DESC_BYTES: usize = 16 * QUEUE_SIZE;
/// 可用环大小（字节）：flags + idx + ring + used_event。
const AVAIL_BYTES: usize = 4 + 2 * QUEUE_SIZE + 2;
/// 传统（legacy）virtqueue 中 used 环的固定偏移；必须按 4096 对齐。
const USED_OFFSET: usize = 4096;
/// desc + avail 与 used 之间的填充字节数。
const QUEUE_PAD_BYTES: usize = USED_OFFSET - DESC_BYTES - AVAIL_BYTES;

const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;

/// 一个 virtqueue 描述符。
#[repr(C)]
#[derive(Clone, Copy)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

/// 可用环（driver 写，device 读）。
#[repr(C)]
struct Avail {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
    used_event: u16,
}

/// used 环中的一项。
#[repr(C)]
#[derive(Clone, Copy)]
struct UsedElem {
    id: u32,
    len: u32,
}

/// used 环（device 写，driver 读）。
#[repr(C)]
struct Used {
    flags: u16,
    idx: u16,
    ring: [UsedElem; QUEUE_SIZE],
    avail_event: u16,
}

/// 一整块队列内存。
///
/// 按 legacy 规范布局：描述符表、可用环之后，used 环从 4096 字节边界开始。
/// 这样同一份内存既可以用于 legacy（QueuePFN），也可以用于 modern（分别写入
/// desc/driver/device 地址）。
#[repr(C, align(4096))]
struct QueueMemory {
    desc: [Desc; QUEUE_SIZE],
    avail: Avail,
    pad: [u8; QUEUE_PAD_BYTES],
    used: Used,
}

/// 请求缓冲区：所有控制命令都复用这一块内存。
const REQ_BYTES: usize = 64;
/// 响应缓冲区：`GET_DISPLAY_INFO` 的响应需要 408 字节。
const RESP_BYTES: usize = 512;

#[repr(C, align(8))]
struct ReqBuf([u8; REQ_BYTES]);

#[repr(C, align(8))]
struct RespBuf([u8; RESP_BYTES]);

/// 一个 `UnsafeCell` 包装，用来在裸机单核环境中安全地放置可变静态数据。
struct SyncCell<T>(core::cell::UnsafeCell<T>);

// SAFETY: 本章程序是单核、无并发的裸机程序，所有访问都是串行的。
unsafe impl<T> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    const fn new(value: T) -> Self {
        Self(core::cell::UnsafeCell::new(value))
    }

    fn get(&self) -> *mut T {
        self.0.get()
    }
}

static QUEUE: SyncCell<QueueMemory> = SyncCell::new(QueueMemory {
    desc: [Desc {
        addr: 0,
        len: 0,
        flags: 0,
        next: 0,
    }; QUEUE_SIZE],
    avail: Avail {
        flags: 0,
        idx: 0,
        ring: [0; QUEUE_SIZE],
        used_event: 0,
    },
    pad: [0; QUEUE_PAD_BYTES],
    used: Used {
        flags: 0,
        idx: 0,
        ring: [UsedElem { id: 0, len: 0 }; QUEUE_SIZE],
        avail_event: 0,
    },
});

static REQUEST: SyncCell<ReqBuf> = SyncCell::new(ReqBuf([0; REQ_BYTES]));
static RESPONSE: SyncCell<RespBuf> = SyncCell::new(RespBuf([0; RESP_BYTES]));

// ---------------------------------------------------------------------------
// virtio-gpu 协议结构
// ---------------------------------------------------------------------------

/// 控制命令公共头。
#[repr(C)]
#[derive(Clone, Copy)]
struct CtrlHdr {
    ty: u32,
    flags: u32,
    fence_id: u64,
    ctx_id: u32,
    padding: u32,
}

impl CtrlHdr {
    const fn new(ty: u32) -> Self {
        Self {
            ty,
            flags: 0,
            fence_id: 0,
            ctx_id: 0,
            padding: 0,
        }
    }
}

/// 矩形。
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GetDisplayInfo {
    hdr: CtrlHdr,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ResourceCreate2d {
    hdr: CtrlHdr,
    resource_id: u32,
    format: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MemEntry {
    addr: u64,
    length: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AttachBacking {
    hdr: CtrlHdr,
    resource_id: u32,
    nr_entries: u32,
    entry: MemEntry,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SetScanout {
    hdr: CtrlHdr,
    rect: Rect,
    scanout_id: u32,
    resource_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TransferToHost2d {
    hdr: CtrlHdr,
    rect: Rect,
    offset: u64,
    resource_id: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ResourceFlush {
    hdr: CtrlHdr,
    rect: Rect,
    resource_id: u32,
    padding: u32,
}

// 控制命令号。
const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;

// 成功响应号。
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;

/// 像素格式：B8G8R8X8，即内存字节序为 B、G、R、X。
const FORMAT_B8G8R8X8_UNORM: u32 = 2;

/// 帧缓冲最大宽度（实际使用显示模式给出的尺寸）。
const MAX_FB_WIDTH: usize = 1280;
/// 帧缓冲最大高度。
const MAX_FB_HEIGHT: usize = 800;
/// 默认显示尺寸：QEMU virtio-gpu 在没有可用显示模式时使用。
const DEFAULT_FB_WIDTH: u32 = 1024;
const DEFAULT_FB_HEIGHT: u32 = 768;

/// 帧缓冲内存，按 4096 字节对齐，便于作为 virtio-gpu 的后备存储。
#[repr(C, align(4096))]
struct Framebuffer([u32; MAX_FB_WIDTH * MAX_FB_HEIGHT]);

static FRAMEBUFFER: SyncCell<Framebuffer> =
    SyncCell::new(Framebuffer([0; MAX_FB_WIDTH * MAX_FB_HEIGHT]));

// ---------------------------------------------------------------------------
// MMIO 读写
// ---------------------------------------------------------------------------

#[inline]
fn mmio_read(base: usize, offset: usize) -> u32 {
    // SAFETY: offset 均来自 virtio-mmio 规范定义的寄存器，base 是探测到的设备地址。
    unsafe { read_volatile((base + offset) as *const u32) }
}

#[inline]
fn mmio_write(base: usize, offset: usize, value: u32) {
    // SAFETY: 同上，写入的是规范定义的 MMIO 寄存器。
    unsafe { write_volatile((base + offset) as *mut u32, value) }
}

/// 逐字节输出字符串，用于初始化日志。
fn log(text: &str) {
    for byte in text.bytes() {
        console_putchar(byte);
    }
}

/// 输出一个十进制无符号整数（便于观察显示尺寸和队列信息）。
fn log_u32(mut value: u32) {
    let mut digits = [0u8; 10];
    let mut len = 0;
    if value == 0 {
        log("0");
        return;
    }
    while value > 0 {
        digits[len] = b'0' + (value % 10) as u8;
        value /= 10;
        len += 1;
    }
    while len > 0 {
        len -= 1;
        console_putchar(digits[len]);
    }
}

// ---------------------------------------------------------------------------
// 驱动主体
// ---------------------------------------------------------------------------

/// virtio-gpu 设备实例。
pub struct Gpu {
    /// MMIO 基地址。
    base: usize,
    /// 资源编号（本程序只创建一个 2D 资源）。
    resource_id: u32,
    /// 已经消费到的 used 环位置。
    last_used: u16,
    /// 帧缓冲宽度。
    pub width: u32,
    /// 帧缓冲高度。
    pub height: u32,
}

/// 扫描 virtio-mmio 槽位并初始化 GPU。
pub fn init() -> Option<Gpu> {
    let base = find_gpu()?;
    log("[gpu] found virtio-gpu at ");
    log_hex(base as u32);
    log("\n");

    reset_and_negotiate(base)?;

    let version = mmio_read(base, REG_VERSION);
    log("[gpu] mmio version = ");
    log_u32(version);
    log("\n");

    let mut gpu = Gpu {
        base,
        resource_id: 1,
        last_used: 0,
        width: DEFAULT_FB_WIDTH,
        height: DEFAULT_FB_HEIGHT,
    };

    if let Some((width, height)) = gpu.get_display_info() {
        log("[gpu] display = ");
        log_u32(width);
        log("x");
        log_u32(height);
        log("\n");
        if width > 0
            && height > 0
            && width as usize <= MAX_FB_WIDTH
            && height as usize <= MAX_FB_HEIGHT
        {
            gpu.width = width;
            gpu.height = height;
        }
    } else {
        log("[gpu] display info unavailable, use default\n");
    }

    gpu.create_resource()?;
    gpu.attach_backing()?;
    gpu.set_scanout()?;
    set_size(gpu.width, gpu.height);

    log("[gpu] framebuffer ready: ");
    log_u32(gpu.width);
    log("x");
    log_u32(gpu.height);
    log("\n");
    Some(gpu)
}

/// 检查所有 virtio-mmio 槽位，返回第一个 GPU 设备的基地址。
fn find_gpu() -> Option<usize> {
    for slot in 0..MMIO_SLOTS {
        let base = MMIO_BASE + slot * MMIO_STRIDE;
        if mmio_read(base, REG_MAGIC) != VIRTIO_MMIO_MAGIC {
            continue;
        }
        let device_id = mmio_read(base, REG_DEVICE_ID);
        if device_id == VIRTIO_ID_GPU {
            return Some(base);
        }
    }
    None
}

/// 输出 32 位十六进制数。
fn log_hex(value: u32) {
    log("0x");
    for shift in (0..8).rev() {
        let nibble = (value >> (shift * 4)) & 0xf;
        let c = if nibble < 10 {
            b'0' + nibble as u8
        } else {
            b'a' + (nibble - 10) as u8
        };
        console_putchar(c);
    }
}

/// 复位设备、协商特性并建立控制队列。
fn reset_and_negotiate(base: usize) -> Option<()> {
    // 1. 复位设备。
    mmio_write(base, REG_STATUS, 0);
    let mut spins = 0u32;
    while mmio_read(base, REG_STATUS) != 0 {
        spins += 1;
        if spins > 1_000_000 {
            log("[gpu] reset timeout\n");
            return None;
        }
        core::hint::spin_loop();
    }

    // 2. 告诉设备：驱动已看到它，并且知道如何操作它。
    mmio_write(base, REG_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);

    // 3. 读取设备特性。GPU 特性位 0 是 VIRGL，本程序只用 2D，必须清除。
    mmio_write(base, REG_DEVICE_FEATURES_SEL, 1);
    let device_features_high = mmio_read(base, REG_DEVICE_FEATURES);

    // 只接受本驱动真正需要的特性：2D 模式下不启用 VIRGL，也不启用
    // EDID/BLOB/CONTEXT_INIT 等可选特性。
    mmio_write(base, REG_DRIVER_FEATURES_SEL, 0);
    mmio_write(base, REG_DRIVER_FEATURES, 0);
    mmio_write(base, REG_DRIVER_FEATURES_SEL, 1);
    // modern 设备必须接受 VIRTIO_F_VERSION_1（特性位 32，即高 32 位的第 0 位）。
    let version = mmio_read(base, REG_VERSION);
    let driver_features_high = if version >= 2 {
        device_features_high & 1
    } else {
        0
    };
    mmio_write(base, REG_DRIVER_FEATURES, driver_features_high);

    // 4. 特性协商完成。
    mmio_write(
        base,
        REG_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
    );
    if mmio_read(base, REG_STATUS) & STATUS_FEATURES_OK == 0 {
        log("[gpu] feature negotiation failed\n");
        return None;
    }

    // 5. 建立控制队列（queue 0）。
    mmio_write(base, REG_QUEUE_SEL, 0);
    let queue_max = mmio_read(base, REG_QUEUE_NUM_MAX);
    if queue_max == 0 {
        log("[gpu] control queue missing\n");
        return None;
    }
    mmio_write(base, REG_QUEUE_NUM, QUEUE_SIZE as u32);

    let queue_addr = QUEUE.get() as u64;
    if version >= 2 {
        // modern virtio-mmio：显式写入三个环的物理地址。
        mmio_write(base, REG_QUEUE_DESC_LOW, queue_addr as u32);
        mmio_write(base, REG_QUEUE_DESC_HIGH, (queue_addr >> 32) as u32);
        let driver_addr = queue_addr + DESC_BYTES as u64;
        mmio_write(base, REG_QUEUE_DRIVER_LOW, driver_addr as u32);
        mmio_write(base, REG_QUEUE_DRIVER_HIGH, (driver_addr >> 32) as u32);
        let device_addr = queue_addr + USED_OFFSET as u64;
        mmio_write(base, REG_QUEUE_DEVICE_LOW, device_addr as u32);
        mmio_write(base, REG_QUEUE_DEVICE_HIGH, (device_addr >> 32) as u32);
        mmio_write(base, REG_QUEUE_READY, 1);
    } else {
        // legacy virtio-mmio：先告诉设备页大小，再给出队列对齐方式和页帧号。
        mmio_write(base, REG_GUEST_PAGE_SIZE, 4096);
        mmio_write(base, REG_QUEUE_ALIGN, 4096);
        mmio_write(base, REG_QUEUE_PFN, (queue_addr >> 12) as u32);
    }

    // 6. 驱动就绪。
    mmio_write(
        base,
        REG_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK,
    );
    Some(())
}

impl Gpu {
    /// 向设备提交一条控制命令，并等待设备消费完成。
    ///
    /// 描述符链固定为：desc[0] 请求，desc[1] 响应（设备可写）。
    fn submit(&mut self, req_len: usize, resp_len: usize) -> bool {
        let queue = QUEUE.get();

        // 清空响应缓冲区，避免上一次命令的残留数据干扰本次判断。
        // 请求缓冲区由各命令构造函数完整写入，无需额外清零。
        // SAFETY: 缓冲区是本模块的静态内存，长度固定且未越界。
        unsafe {
            core::ptr::write_bytes(RESPONSE.get() as *mut u8, 0, RESP_BYTES);
        }

        // 填写描述符。
        // SAFETY: queue 指向 4096 对齐的静态队列内存，索引均在 QUEUE_SIZE 内。
        unsafe {
            (*queue).desc[0] = Desc {
                addr: REQUEST.get() as u64,
                len: req_len as u32,
                flags: VIRTQ_DESC_F_NEXT,
                next: 1,
            };
            (*queue).desc[1] = Desc {
                addr: RESPONSE.get() as u64,
                len: resp_len as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            };
        }
        fence(Ordering::SeqCst);

        // 把描述符链头（0）放入可用环。
        // SAFETY: avail.idx 由驱动维护，取模后不会越界。
        unsafe {
            let avail_idx = read_volatile(addr_of!((*queue).avail.idx));
            write_volatile(
                addr_of_mut!((*queue).avail.ring[avail_idx as usize % QUEUE_SIZE]),
                0,
            );
            fence(Ordering::SeqCst);
            write_volatile(addr_of_mut!((*queue).avail.idx), avail_idx.wrapping_add(1));
        }
        fence(Ordering::SeqCst);

        // 通知设备处理 queue 0。
        mmio_write(self.base, REG_QUEUE_NOTIFY, 0);

        // 等待 used 环更新。
        let mut spins = 0u64;
        loop {
            // SAFETY: used 环由设备写入，使用 volatile 读取。
            let used_idx = unsafe { read_volatile(addr_of!((*queue).used.idx)) };
            if used_idx != self.last_used {
                fence(Ordering::SeqCst);
                // SAFETY: 已确认设备写入了新的 used 项。
                let head = unsafe {
                    read_volatile(addr_of!(
                        (*queue).used.ring[self.last_used as usize % QUEUE_SIZE]
                    ))
                    .id
                };
                self.last_used = self.last_used.wrapping_add(1);
                return head == 0;
            }
            spins += 1;
            if spins > 100_000_000 {
                log("[gpu] command timeout\n");
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// 读取响应头中的类型。
    fn response_type() -> u32 {
        // SAFETY: 响应缓冲区由设备写入，使用 volatile 读取第一个字。
        unsafe { read_volatile(RESPONSE.get() as *const u32) }
    }

    /// 查询显示信息，返回第一个已启用显示模式的分辨率。
    fn get_display_info(&mut self) -> Option<(u32, u32)> {
        // SAFETY: REQUEST 尺寸足够容纳一个 CtrlHdr。
        unsafe {
            write_volatile(
                REQUEST.get() as *mut GetDisplayInfo,
                GetDisplayInfo {
                    hdr: CtrlHdr::new(CMD_GET_DISPLAY_INFO),
                },
            );
        }
        let req_len = core::mem::size_of::<GetDisplayInfo>();
        if !self.submit(req_len, RESP_BYTES) || Self::response_type() != RESP_OK_DISPLAY_INFO {
            log("[gpu] GET_DISPLAY_INFO failed\n");
            return None;
        }

        // 响应布局：CtrlHdr(24) + pmodes[16]，每个 pmodes 为 24 字节
        // （rect:16 + enabled:4 + flags:4）。
        let base = RESPONSE.get() as *const u8;
        for index in 0..16usize {
            let offset = 24 + index * 24;
            // SAFETY: 响应缓冲区 512 字节，偏移最大 24 + 15*24 + 20 < 512。
            let enabled = unsafe { read_volatile(base.add(offset + 16) as *const u32) };
            if enabled != 0 {
                // SAFETY: 同上，rect 的宽高位于偏移 +8 和 +12。
                let width = unsafe { read_volatile(base.add(offset + 8) as *const u32) };
                let height = unsafe { read_volatile(base.add(offset + 12) as *const u32) };
                return Some((width, height));
            }
        }
        None
    }

    /// 创建与帧缓冲同尺寸的 2D 资源。
    fn create_resource(&mut self) -> Option<()> {
        // SAFETY: REQUEST 足够容纳 ResourceCreate2d。
        unsafe {
            write_volatile(
                REQUEST.get() as *mut ResourceCreate2d,
                ResourceCreate2d {
                    hdr: CtrlHdr::new(CMD_RESOURCE_CREATE_2D),
                    resource_id: self.resource_id,
                    format: FORMAT_B8G8R8X8_UNORM,
                    width: self.width,
                    height: self.height,
                },
            );
        }
        let req_len = core::mem::size_of::<ResourceCreate2d>();
        if !self.submit(req_len, 24) || Self::response_type() != RESP_OK_NODATA {
            log("[gpu] RESOURCE_CREATE_2D failed\n");
            return None;
        }
        Some(())
    }

    /// 把静态帧缓冲绑定为资源的后备存储。
    fn attach_backing(&mut self) -> Option<()> {
        let framebuffer_addr = FRAMEBUFFER.get() as u64;
        let length = self.width * self.height * 4;
        // SAFETY: REQUEST 足够容纳 AttachBacking。
        unsafe {
            write_volatile(
                REQUEST.get() as *mut AttachBacking,
                AttachBacking {
                    hdr: CtrlHdr::new(CMD_RESOURCE_ATTACH_BACKING),
                    resource_id: self.resource_id,
                    nr_entries: 1,
                    entry: MemEntry {
                        addr: framebuffer_addr,
                        length,
                        padding: 0,
                    },
                },
            );
        }
        let req_len = core::mem::size_of::<AttachBacking>();
        if !self.submit(req_len, 24) || Self::response_type() != RESP_OK_NODATA {
            log("[gpu] RESOURCE_ATTACH_BACKING failed\n");
            return None;
        }
        Some(())
    }

    /// 把资源设置为 scanout 0 的输出。
    fn set_scanout(&mut self) -> Option<()> {
        // SAFETY: REQUEST 足够容纳 SetScanout。
        unsafe {
            write_volatile(
                REQUEST.get() as *mut SetScanout,
                SetScanout {
                    hdr: CtrlHdr::new(CMD_SET_SCANOUT),
                    rect: Rect {
                        x: 0,
                        y: 0,
                        width: self.width,
                        height: self.height,
                    },
                    scanout_id: 0,
                    resource_id: self.resource_id,
                },
            );
        }
        let req_len = core::mem::size_of::<SetScanout>();
        if !self.submit(req_len, 24) || Self::response_type() != RESP_OK_NODATA {
            log("[gpu] SET_SCANOUT failed\n");
            return None;
        }
        Some(())
    }

    /// 把帧缓冲内容刷新到屏幕。
    pub fn flush(&mut self) {
        let rect = Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        };

        // 先把像素内容“传输”到 host（2D 模式下 QEMU 会直接读后备内存）。
        // SAFETY: REQUEST 足够容纳 TransferToHost2d。
        unsafe {
            write_volatile(
                REQUEST.get() as *mut TransferToHost2d,
                TransferToHost2d {
                    hdr: CtrlHdr::new(CMD_TRANSFER_TO_HOST_2D),
                    rect,
                    offset: 0,
                    resource_id: self.resource_id,
                    padding: 0,
                },
            );
        }
        let req_len = core::mem::size_of::<TransferToHost2d>();
        if !self.submit(req_len, 24) || Self::response_type() != RESP_OK_NODATA {
            log("[gpu] TRANSFER_TO_HOST_2D failed\n");
            return;
        }

        // 再请求 host 重绘这一区域。
        // SAFETY: REQUEST 足够容纳 ResourceFlush。
        unsafe {
            write_volatile(
                REQUEST.get() as *mut ResourceFlush,
                ResourceFlush {
                    hdr: CtrlHdr::new(CMD_RESOURCE_FLUSH),
                    rect,
                    resource_id: self.resource_id,
                    padding: 0,
                },
            );
        }
        let req_len = core::mem::size_of::<ResourceFlush>();
        if !self.submit(req_len, 24) || Self::response_type() != RESP_OK_NODATA {
            log("[gpu] RESOURCE_FLUSH failed\n");
        }
    }
}

// ---------------------------------------------------------------------------
// 帧缓冲绘制接口
// ---------------------------------------------------------------------------

/// 用指定颜色清空整个帧缓冲。
#[inline]
pub fn clear(color: u32) {
    let count = current_width() * current_height();
    // SAFETY: count 不超过 MAX_FB_WIDTH * MAX_FB_HEIGHT，指针来自静态帧缓冲。
    unsafe {
        let framebuffer = FRAMEBUFFER.get() as *mut u32;
        for index in 0..count {
            write_volatile(framebuffer.add(index), color);
        }
    }
}

/// 在指定行上填充一段水平像素（`x0` 与 `x1` 均包含）。
///
/// 越界部分会被裁剪到帧缓冲范围内。
#[inline]
pub fn fill_span(y: usize, x0: i32, x1: i32, color: u32) {
    let width = current_width();
    if y >= current_height() || width == 0 {
        return;
    }
    let mut start = x0;
    let mut end = x1;
    if start < 0 {
        start = 0;
    }
    if end >= width as i32 {
        end = width as i32 - 1;
    }
    if start > end {
        return;
    }

    // SAFETY: start/end 已裁剪到 [0, width)，行号已检查。
    unsafe {
        let framebuffer = FRAMEBUFFER.get() as *mut u32;
        let row = framebuffer.add(y * width);
        for x in start..=end {
            write_volatile(row.add(x as usize), color);
        }
    }
}

/// 当前实际使用的帧缓冲宽度。
fn current_width() -> usize {
    // 由 `tangram` 在绘制前通过 `set_size` 设置；未设置时使用默认宽度。
    // 这里读取一个静态变量，避免每帧重复查询设备。
    let size = FB_SIZE.get();
    // SAFETY: 单核访问。
    let width = unsafe { read_volatile(addr_of!((*size).0)) };
    if width == 0 {
        DEFAULT_FB_WIDTH as usize
    } else {
        width
    }
}

/// 当前实际使用的帧缓冲高度。
fn current_height() -> usize {
    let size = FB_SIZE.get();
    // SAFETY: 单核访问。
    let height = unsafe { read_volatile(addr_of!((*size).1)) };
    if height == 0 {
        DEFAULT_FB_HEIGHT as usize
    } else {
        height
    }
}

/// 由 GPU 初始化后设置当前帧缓冲尺寸（宽、高）。
pub fn set_size(width: u32, height: u32) {
    let size = FB_SIZE.get();
    // SAFETY: 单核访问，写入的是两个 usize。
    unsafe {
        write_volatile(addr_of_mut!((*size).0), width as usize);
        write_volatile(addr_of_mut!((*size).1), height as usize);
    }
}

static FB_SIZE: SyncCell<(usize, usize)> = SyncCell::new((0, 0));
