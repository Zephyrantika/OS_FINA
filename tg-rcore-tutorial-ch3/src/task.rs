//! 任务管理模块
//!
//! 定义了任务控制块（Task Control Block, TCB）和调度事件，
//! 是多道程序系统的核心数据结构。
//!
//! ## 与第二章的区别
//!
//! 第二章的批处理系统中，用户上下文直接在 `rust_main` 的局部变量中管理。
//! 本章将其封装到 `TaskControlBlock` 中，每个任务拥有独立的 TCB，
//! 包含用户上下文、完成状态和独立的用户栈，支持多任务并发。
//!
//! 教程阅读建议：
//!
//! - 先看 `TaskControlBlock` 字段：理解“上下文 + 栈 + 状态位”最小任务模型；
//! - 再看 `handle_syscall`：理解系统调用结果如何映射成调度事件；
//! - 最后对照 `ch3/src/main.rs`：把“事件生成”和“事件消费”串成闭环。

use tg_kernel_context::LocalContext;
use tg_syscall::{Caller, SyscallId};

// ========== 练习：系统调用计数（trace 功能所需） ==========
//
// 为什么不在 `TaskControlBlock` 里直接放一个计数数组？
// 因为 `rust_main` 中的 `tcbs` 数组是分配在内核栈上的局部变量，而 32 个 TCB
// 本身（每个含 8 KiB 用户栈）已经占满了 272 KiB 的内核栈。若给每个 TCB 再加
// 一个几百项的计数数组，会直接导致内核栈溢出。
//
// 因此这里用一个独立的全局二维数组 `SYSCALL_COUNTS`（位于 .bss 段）按
// “任务下标 × 系统调用号”保存计数；主循环在切换到某任务前通过
// `set_current_task` 记录当前任务下标，`handle_syscall` 与 trace 实现
// 再通过该下标读写属于当前任务的那一行，从而做到“每个任务各自的调用历史”。

/// 统计表支持的最大系统调用号（ch3 测例用到的 64/93/113/124/410 均在此范围内）。
const MAX_SYSCALL_ID: usize = 512;

/// 每个任务的系统调用次数统计表。
///
/// 第一维是任务下标（与 `rust_main` 中 `tcbs` 的下标一致），
/// 第二维是系统调用号。使用 `u32` 既足够大（计数值不会溢出），
/// 又比 `usize` 更省空间。
static mut SYSCALL_COUNTS: [[u32; MAX_SYSCALL_ID]; crate::APP_CAPACITY] =
    [[0; MAX_SYSCALL_ID]; crate::APP_CAPACITY];

/// 当前正在运行的任务下标，由主循环在每次 `execute()` 之前设置。
static mut CURRENT_TASK: usize = 0;

/// 设置当前正在运行的任务下标。
///
/// 必须在切换到该任务的用户态之前调用，这样之后的系统调用统计
/// 才能记到正确的任务名下。
#[inline]
pub fn set_current_task(index: usize) {
    // 使用 `addr_of_mut!` 而不是 `&mut`，避免在 edition 2024 下
    // 触发 `static_mut_refs` 警告/错误。
    unsafe { *core::ptr::addr_of_mut!(CURRENT_TASK) = index };
}

/// 读取当前正在运行的任务下标。
#[inline]
fn current_task_index() -> usize {
    unsafe { *core::ptr::addr_of!(CURRENT_TASK) }
}

/// 记录一次系统调用：把当前任务的该调用号计数加一。
///
/// `handle_syscall` 在真正分发系统调用之前调用它，因此
/// `trace(2, id, _)` 查询时，本次 trace 调用本身也已经被计入，
/// 这正是测例所要求的行为。
#[inline]
pub fn record_syscall(syscall_id: usize) {
    // 超出统计表范围的调用号直接忽略（这些调用不在 ch3 测例中）。
    if syscall_id < MAX_SYSCALL_ID {
        let task = current_task_index();
        unsafe {
            let counts = core::ptr::addr_of_mut!(SYSCALL_COUNTS);
            // 饱和加法，避免极端情况下 u32 溢出回绕。
            (*counts)[task][syscall_id] = (*counts)[task][syscall_id].saturating_add(1);
        }
    }
}

/// 查询当前任务的某个系统调用已经发生的次数。
///
/// 超出统计表范围时返回 0（表示从未调用过该编号的调用）。
#[inline]
pub fn syscall_count(syscall_id: usize) -> usize {
    if syscall_id >= MAX_SYSCALL_ID {
        return 0;
    }
    unsafe {
        let counts = core::ptr::addr_of!(SYSCALL_COUNTS);
        (*counts)[current_task_index()][syscall_id] as usize
    }
}

/// 任务控制块（Task Control Block, TCB）
///
/// 每个用户程序对应一个 TCB，包含：
/// - `ctx`：用户态上下文（所有通用寄存器 + 控制寄存器），用于任务切换时保存/恢复状态
/// - `finish`：任务是否已完成（退出或被杀死）
/// - `stack`：用户栈空间（8 KiB），每个任务有独立的栈
pub struct TaskControlBlock {
    /// 用户态上下文：保存 Trap 时的所有寄存器状态
    ctx: LocalContext,
    /// 任务完成标志：true 表示已退出或被杀死
    pub finish: bool,
    /// 用户栈：8 KiB（1024 个 usize = 1024 × 8 = 8192 字节）
    /// 每个任务拥有独立的栈空间，避免栈溢出影响其他任务
    stack: [usize; 1024],
}

/// 调度事件
///
/// `handle_syscall` 处理完系统调用后返回此枚举，
/// 告知主循环应该如何调度当前任务。
pub enum SchedulingEvent {
    /// 系统调用处理完成，继续执行当前任务（如 write、clock_gettime）
    None,
    /// 任务主动让出 CPU（yield 系统调用），切换到下一个任务
    Yield,
    /// 任务请求退出（exit 系统调用），附带退出码
    Exit(usize),
    /// 不支持的系统调用，附带系统调用 ID
    UnsupportedSyscall(SyscallId),
}

impl TaskControlBlock {
    /// 零值常量：用于数组初始化
    pub const ZERO: Self = Self {
        ctx: LocalContext::empty(),
        finish: false,
        stack: [0; 1024],
    };

    /// 初始化一个任务
    ///
    /// - 清零用户栈
    /// - 创建用户态上下文，设置入口地址和 `sstatus.SPP = User`
    /// - 将栈指针设置为用户栈的栈顶（高地址端）
    pub fn init(&mut self, entry: usize) {
        self.stack.fill(0);
        self.finish = false;
        self.ctx = LocalContext::user(entry);
        // 栈从高地址向低地址增长，所以 sp 指向栈顶（数组末尾之后的地址）
        *self.ctx.sp_mut() = self.stack.as_ptr() as usize + core::mem::size_of_val(&self.stack);
    }

    /// 执行此任务
    ///
    /// 恢复用户寄存器并执行 `sret` 切换到 U-mode。
    /// 当用户程序触发 Trap 后返回到此函数的调用处。
    #[inline]
    pub unsafe fn execute(&mut self) {
        unsafe { self.ctx.execute() };
    }

    /// 处理系统调用，返回调度事件
    ///
    /// 从用户上下文中提取系统调用 ID（a7 寄存器）和参数（a0-a5 寄存器），
    /// 分发到对应的处理函数，并将返回值写回 a0 寄存器。
    pub fn handle_syscall(&mut self) -> SchedulingEvent {
        use tg_syscall::{SyscallId as Id, SyscallResult as Ret};
        use SchedulingEvent as Event;

        // a7 寄存器存放 syscall ID
        let id: SyscallId = self.ctx.a(7).into();
        // 【练习改动】在分发之前先统计本次系统调用。
        // 这样当 `trace(2, id, _)` 查询计数时，本次 trace 调用本身也已被计入，
        // 满足“本次调用也计入统计”的约定（测例中 count_syscall(SYS_TRACE)
        // 第一次返回 1，第二次返回 2……）。
        record_syscall(id.0);
        // a0-a5 寄存器存放系统调用参数
        let args = [
            self.ctx.a(0),
            self.ctx.a(1),
            self.ctx.a(2),
            self.ctx.a(3),
            self.ctx.a(4),
            self.ctx.a(5),
        ];
        match tg_syscall::handle(Caller { entity: 0, flow: 0 }, id, args) {
            Ret::Done(ret) => match id {
                // exit 系统调用：返回退出事件
                Id::EXIT => Event::Exit(self.ctx.a(0)),
                // yield 系统调用：返回让出事件
                Id::SCHED_YIELD => {
                    *self.ctx.a_mut(0) = ret as _;
                    self.ctx.move_next(); // sepc += 4，跳过 ecall 指令
                    Event::Yield
                }
                // 其他系统调用（如 write、clock_gettime）：继续执行
                _ => {
                    *self.ctx.a_mut(0) = ret as _;
                    self.ctx.move_next(); // sepc += 4，跳过 ecall 指令
                    Event::None
                }
            },
            // 不支持的系统调用
            Ret::Unsupported(_) => Event::UnsupportedSyscall(id),
        }
    }
}
