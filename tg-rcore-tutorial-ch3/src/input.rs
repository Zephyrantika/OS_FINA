//! 键盘输入子系统（练习 5：贪吃蛇游戏的输入支持）
//!
//! 同时提供两种输入方式：
//!
//! - **轮询式（polling）**：`read` 系统调用每次主动查询 UART 是否有数据，
//!   有就取走，没有就立即返回 0，用户态自行决定什么时候再来问。
//! - **中断式（interrupt）**：打开 UART 的接收中断，经 PLIC 上报为 S 态外部中断；
//!   中断处理程序把字符放进环形缓冲区，`read` 只是从缓冲区取字符，
//!   用户态无需反复查询硬件，CPU 可以去做别的事情（或被调度器切走）。
//!
//! ## 为什么不用 `tg_sbi::console_getchar()`
//!
//! `tg-sbi` 在 `nobios` 模式下的 `handle_console_getchar` 是**忙等**实现：
//! 没有字符时会一直循环在 M 态，无法做到“没有按键就立即返回”。
//! 因此这里越过 SBI，直接操作 QEMU virt 平台的 16550a UART 寄存器。
//!
//! ## 硬件地址（QEMU virt）
//!
//! - UART0：`0x1000_0000`，中断号 10
//! - PLIC：`0x0c00_0000`，hart0 的 S 态上下文编号为 1

// 环形缓冲区只在中断模式下存在，因此这组导入按特性条件编译，
// 避免轮询构建触发 unused_imports（本 crate 开启了 deny(warnings)）。
#[cfg(feature = "snake-irq")]
use core::ptr::{addr_of, addr_of_mut};

/// UART0 的 MMIO 基址。
const UART_BASE: usize = 0x1000_0000;
/// 接收缓冲寄存器（读），与发送寄存器同偏移。
const UART_RBR: usize = UART_BASE;
/// 中断使能寄存器。
#[cfg(feature = "snake-irq")]
const UART_IER: usize = UART_BASE + 1;
/// FIFO 控制寄存器（写）。
#[cfg(feature = "snake-irq")]
const UART_FCR: usize = UART_BASE + 2;
/// 线路状态寄存器。
const UART_LSR: usize = UART_BASE + 5;
/// LSR 的 bit0：接收缓冲区有数据。
const LSR_RX_READY: u8 = 1 << 0;
/// UART0 在 PLIC 上的中断号。
#[cfg(feature = "snake-irq")]
const UART_IRQ: usize = 10;

/// PLIC 基址。
#[cfg(feature = "snake-irq")]
const PLIC_BASE: usize = 0x0c00_0000;
/// 中断优先级寄存器（每个中断源 4 字节）。
#[cfg(feature = "snake-irq")]
const PLIC_PRIORITY: usize = PLIC_BASE + 4 * UART_IRQ;
/// hart0 S 态上下文（context 1）的中断使能寄存器：0x2000 + 0x80 * 1。
#[cfg(feature = "snake-irq")]
const PLIC_ENABLE: usize = PLIC_BASE + 0x2080;
/// context 1 的优先级阈值：0x20_0000 + 0x1000 * 1。
#[cfg(feature = "snake-irq")]
const PLIC_THRESHOLD: usize = PLIC_BASE + 0x201000;
/// context 1 的认领/完成寄存器：0x20_0004 + 0x1000 * 1。
#[cfg(feature = "snake-irq")]
const PLIC_CLAIM: usize = PLIC_BASE + 0x201004;

/// 环形缓冲区容量。
#[cfg(feature = "snake-irq")]
const RX_CAPACITY: usize = 128;

/// 中断方式下由中断处理程序写入的按键环形缓冲区。
#[cfg(feature = "snake-irq")]
static mut RX_BUF: [u8; RX_CAPACITY] = [0; RX_CAPACITY];
/// 写指针（中断上下文写）。
#[cfg(feature = "snake-irq")]
static mut RX_HEAD: usize = 0;
/// 读指针（系统调用上下文读）。
#[cfg(feature = "snake-irq")]
static mut RX_TAIL: usize = 0;

/// 从 UART 读一个字符；没有数据时返回 `None`（非阻塞）。
#[inline]
fn uart_try_read() -> Option<u8> {
    // SAFETY: 读写的是 QEMU virt 平台固定 MMIO 地址，属于设备寄存器访问。
    unsafe {
        let lsr = (UART_LSR as *const u8).read_volatile();
        if lsr & LSR_RX_READY != 0 {
            Some((UART_RBR as *const u8).read_volatile())
        } else {
            None
        }
    }
}

/// 把一个字符放入环形缓冲区；缓冲区满时丢弃该字符。
#[cfg(feature = "snake-irq")]
#[inline]
fn push(c: u8) {
    // SAFETY: 使用 addr_of/addr_of_mut 取得裸指针，避免 edition 2024 下
    // 对 `static mut` 直接取引用带来的未定义行为风险。
    unsafe {
        let head = *addr_of!(RX_HEAD);
        let next = (head + 1) % RX_CAPACITY;
        // 留一个空位用于区分“满”和“空”。
        if next != *addr_of!(RX_TAIL) {
            (*addr_of_mut!(RX_BUF))[head] = c;
            *addr_of_mut!(RX_HEAD) = next;
        }
    }
}

/// 从环形缓冲区取一个字符；为空返回 `None`。
#[cfg(feature = "snake-irq")]
#[inline]
fn pop() -> Option<u8> {
    // SAFETY: 同 `push`，仅通过裸指针访问静态缓冲区。
    unsafe {
        let head = *addr_of!(RX_HEAD);
        let tail = *addr_of!(RX_TAIL);
        if head == tail {
            None
        } else {
            let c = (*addr_of!(RX_BUF))[tail];
            *addr_of_mut!(RX_TAIL) = (tail + 1) % RX_CAPACITY;
            Some(c)
        }
    }
}

/// 读取一个按键（非阻塞）。
///
/// 两种输入模式在这里彻底分开，以便能真实地验证各自的通路：
/// - **中断模式**：只从 `handle_irq` 填充的环形缓冲区取字符。
///   如果 UART 中断没有真正生效，这里将永远读不到按键——因此
///   “中断模式下游戏能玩”就等价于“UART 中断链路是通的”。
/// - **轮询模式**：环形缓冲区始终为空，直接查询 UART 的线路状态寄存器。
#[inline]
pub fn poll_char() -> Option<u8> {
    #[cfg(feature = "snake-irq")]
    {
        pop()
    }
    #[cfg(not(feature = "snake-irq"))]
    {
        uart_try_read()
    }
}

/// 初始化中断式输入。
///
/// 步骤：
/// 1. 设置 UART0 在 PLIC 中的优先级并使能该中断源（context 1 = hart0 S 态）；
/// 2. 把 PLIC 优先级阈值设为 0，允许所有优先级的中断通过；
/// 3. 打开 UART 的“接收数据可用”中断，并清空 FIFO；
/// 4. 打开 `sie.SEIE`，允许 S 态接收外部中断。
///
/// 完成后，用户态运行时按下的按键会触发外部中断，
/// 由 `rust_main` 的陷阱处理分支调用 [`handle_irq`] 收集字符。
#[cfg(feature = "snake-irq")]
pub fn init_irq() {
    // SAFETY: 写入的都是 QEMU virt 平台上 UART/PLIC 的固定 MMIO 寄存器，
    // 以及当前 hart 的 sie CSR。
    unsafe {
        // 1) UART0 中断优先级设为 1（QEMU 默认优先级为 0 时不会上报中断）。
        (PLIC_PRIORITY as *mut u32).write_volatile(1);
        // 2) 使能 context 1 的 UART0 中断（中断号 10 位于第 0 个使能字）。
        (PLIC_ENABLE as *mut u32).write_volatile(1 << (UART_IRQ % 32));
        // 3) 阈值置 0：允许优先级大于 0 的中断通过。
        (PLIC_THRESHOLD as *mut u32).write_volatile(0);
        // 4) 打开并清空 UART FIFO，避免上电残留数据。
        (UART_FCR as *mut u8).write_volatile(0x07);
        // 5) 只打开“接收数据可用”中断（IER bit0）。
        (UART_IER as *mut u8).write_volatile(0x01);
        // 6) 允许 S 态外部中断。
        riscv::register::sie::set_sext();
    }
}

/// 处理 UART 外部中断。
///
/// 从中断控制器认领中断号，如果是 UART0，就把接收 FIFO 里的字符
/// 全部搬进环形缓冲区，最后写回认领寄存器完成本次中断。
#[cfg(feature = "snake-irq")]
pub fn handle_irq() {
    // SAFETY: 对 PLIC 认领/完成寄存器与 UART 数据寄存器的 MMIO 访问。
    unsafe {
        let irq = (PLIC_CLAIM as *const u32).read_volatile();
        if irq as usize == UART_IRQ {
            // 一次中断可能带来多个字符（FIFO），循环取空。
            while let Some(c) = uart_try_read() {
                push(c);
            }
        }
        // 通知 PLIC 本次中断已处理完毕，允许同一中断源再次上报。
        (PLIC_CLAIM as *mut u32).write_volatile(irq);
    }
}
