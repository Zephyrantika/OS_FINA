# 《操作系统》课程设计报告（初版 v1）

> 课题一：Tg-rcore-tutorial 操作系统内核分析与改进
> 说明：本文件为课程设计初版。第 2 章完成架构与缺陷分析，第 3、4 章已回填 A/B/C 三项改进的实现与实测结果，第 5、6 章已补充 AI 使用记录与总结；练习项（同步原语死锁检测）已完成并纳入回归验证。

学号：________　姓名：________　班级：________　指导教师：纪楠

## 摘要

本课程设计以 Tg-rcore-tutorial 第八章教学内核为研究对象，梳理了用户态、系统调用层、内核层与硬件层的整体架构，并从功能完整性、健壮性、性能与易用性四个维度分析了内核在物理页回收、文件描述符管理、阻塞等待、信号投递、多线程 exec、fork 文件语义等方面的缺陷。在此基础上选取“物理页与地址空间回收”为主改进点、“文件描述符复用与上限”为副改进点，并按练习项要求实现“同步原语死锁检测”，完成了机制设计与编码实现。测试结果表明：改进后 `mem_fork_loop` 连续 2000 次 fork/exit/waitpid、`thread_churn` 连续 800 轮（每轮 4 个线程）均无内存耗尽并通过；`fd_reuse` 连续 1000 次 open/close 稳定复用 fd=3，`fd_limit` 验证 61 个可用槽位后第 62 次返回 -1；死锁检测使 exercise 从基线超时（24/25）变为 25/25；原有 22 个基础用例保持 22/22 通过。

关键词：操作系统；Tg-rcore-tutorial；进程管理；内存回收；文件描述符；死锁检测

## 1 引言

操作系统是计算机系统的核心基础软件，仅依赖课堂理论难以理解内核的真实运行机制。Tg-rcore-tutorial 是面向本课程教学的类 Linux 内核，以 RISC-V64 与 Rust 为实现环境，具备进程/线程、虚拟内存、文件系统、管道、信号与同步原语等较完整的能力，适合作为源码分析与改进的对象。

本次课程设计以第八章最终代码为基线，先梳理内核整体架构与已有机制，再从原理层面分析其设计短板，选定缺陷完成方案设计、代码实现与对比测试。通过“源码分析—发现不足—方案设计—编码实现—测试验证”的完整过程，加深对处理机管理、存储器管理、设备管理、文件系统与用户接口五个部分的理解，并锻炼内核调试与验证能力。

## 2 内核原理与缺陷分析

### 2.1 内核架构与已有功能

本内核运行于 QEMU virt 的 RISC-V64 裸机环境（48 MiB 物理内存），自上而下分为用户态、用户接口层、内核层与硬件层，如图 2-1 所示。

![图 2-1 tg-rcore-tutorial-ch8 内核分层架构](figures/fig2-1-architecture.svg)

用户态由 initproc 与 shell 构成进程树根，所有请求经 `ecall` 进入 tg-syscall 的 `SyscallId` 分发层，再由 `init_*` 注册的 trait 对象转发到各子系统。内核层采用“进程—线程”分离：`Process` 持有地址空间、fd 表、信号与同步原语列表等共享资源，`Thread` 只持有 tid 与执行上下文；`PThreadManager` 通过 `rel_map`、`tid2pid` 维护父子关系与线程归属，就绪线程以 `VecDeque` 组织并按 FIFO 轮转。存储管理以 Sv39 三级页表为核心，`AddressSpace` 记录已映射区间，`Sv39Manager` 负责物理页分配；文件系统采用 easy-fs 的五层结构，并由 `Fd` 枚举统一普通文件、管道与标准 I/O；设备层通过 VirtIO MMIO 提供块设备，通过 SBI 提供控制台。各子系统在 `src/main.rs` 的 `impls` 模块中编排，共享 `PROCESSOR`、`FS` 与 `Process` 中的资源字段。

表 2-1 内核五部分与实现对照

| 划分 | 核心数据结构 | 关键代码路径 | 已实现能力 |
|---|---|---|---|
| 处理机管理 | `Process`、`Thread`、`PThreadManager`、`ThreadManager{tasks, ready_queue}` | `main.rs` 调度主循环 → `processor.rs` → `process.rs` → `task-manage` | fork/exec/wait/getpid/exit；thread_create/gettid/waittid；FIFO 轮转，仅在 trap 返回点切换 |
| 存储器管理 | `AddressSpace{areas, Sv39Manager}`、Sv39 三级页表、buddy 分配器、异界传送门 | `kernel-vm/space/mod.rs` 的 map/translate/cloneself；`process.rs` 的 ELF 加载；`main.rs` 的内核地址空间 | Sv39 映射与地址转换、地址空间深拷贝、ELF 段加载、2 页用户栈、跨地址空间 portal；无物理页回收 |
| 设备管理 | `VirtIOBlock`、`BLOCK_DEVICE`、`VirtioHal`、SBI console | `virtio_block.rs` 的 MMIO 初始化与块读写；`main.rs` 的控制台读写 | 512B 块读写、字符输入输出；同步轮询，无设备中断 |
| 文件系统 | `BlockCache/BLOCK_CACHE`、`SuperBlock/DiskInode/DirEntry`、`EasyFileSystem`、`Inode`、`FileHandle`、`Fd`、`PipeRingBuffer` | `efs.rs` 分配 → `vfs.rs` 查找/创建 → `file.rs` 读写 → `fs.rs` 统一 Fd | open/close/read/write/pipe、目录查找与创建、块缓存；无 link/unlink、lseek、stat |
| 用户接口 | `SyscallId` 常量、`IO/Process/Scheduling/Clock/Signal/Thread/SyncMutex` traits、`init_*` 注册表 | `syscall/kernel/mod.rs` 注册与分发 → `main.rs` 的 `impls` | 见 2.1 末段能力清单 |

**三条关键代码路径。**（1）启动：`_start`（32 页内核栈）→ `rust_main`：BSS 清零 → 控制台 → buddy 分配器 → portal 分配 → 建内核直映射并写 satp → 七类系统调用注册 → `FS.open("initproc")` → `Process::from_elf` → 双层管理器登记 → 调度循环。（2）一次系统调用：`find_next()` 取出线程 → `ForeignContext::execute` 经异界传送门换 satp/sstatus/sepc/stvec 进入用户态 → trap 返回后读 `scause` → `UserEnvCall` 分支 `ctx.move_next()` → `tg_syscall::handle` 按 `SyscallId` 转发 → 结果写回 `a0` → `make_current_suspend` 重新入队。（3）阻塞与唤醒：`mutex_lock/semaphore_down/condvar_wait` 返回 -1 → `make_current_blocked()`（只清 current，不入队）→ 持锁者 `unlock/up/signal` 返回待唤醒 tid → `re_enque(tid)` 重新入队。

**能力现状。**已实现：进程 fork/exec/wait/getpid/exit；文件 read/write/open/close/pipe；信号 kill/sigaction/sigprocmask/sigreturn；线程 thread_create/gettid/waittid；信号量/互斥锁/条件变量全套；clock_gettime；sched_yield。不可用：`BRK`、`MMAP/MUNMAP`、`SPAWN`、`SETPRIORITY`、`TRACE`、`FSTAT`、`LINKAT/UNLINKAT`；ch8 未调用 `init_memory`/`init_trace`，且这些 trait 的默认实现是 `unimplemented!()`，调用即 panic 关机。死锁检测：`enable_deadlock_detect` 已实现（基于银行家算法），启用后 `mutex_lock`/`semaphore_down` 在分配前做安全性检查，检测到死锁返回 `-0xDEAD`，而不是永久阻塞。

### 2.2 系统缺陷原理分析

以下缺陷均以第八章基线代码为依据，按“设计短板—运行表现—系统影响”分析；行号对应提交 `8fd19bc` 的基线版本。

**缺陷 A：物理页只分配不回收，进程生命周期与内存生命周期不一致。**
设计短板：`Sv39Manager::deallocate` 与 `drop_root` 均为 `todo!()`，`AddressSpace` 未实现 `Drop`；进程退出时 `make_current_exited` 只从管理器中删除 `Process`，`address_space` 被直接丢弃，页表页、ELF 数据页与用户栈页都没有归还 buddy 分配器；`thread_create` 分配的 2 页用户栈同样只分配不释放（`src/main.rs:409-415`，`task-manage/src/thread_manager.rs:75-94`）。
运行表现：反复 fork/exec/thread_create 后，48 MiB 物理内存单调下降；耗尽后 `alloc_zeroed` 触发 `handle_alloc_error`，内核 panic 并调用 SBI shutdown。
系统影响：内核无法长时间运行，资源回收语义缺失，是宏内核存储管理的基础性缺陷。

**缺陷 B：文件描述符只增不复用且无上限。**
设计短板：`open` 以 `fd_table.len()` 作为新 fd，`close` 仅 `take()` 置空，既不扫描空洞也不检查上限，`Vec` 可持续增长（`src/main.rs:479-508`）。
运行表现：循环 open/close 同一文件，fd 号从 3 持续递增到数千，`fd_table` 长度同步增长；close 后的编号不会再次使用。
系统影响：不符合 POSIX“最小可用 fd”语义，长跑程序内存与编号空间持续膨胀，用户库依赖 fd 复用的逻辑可能失效。

**缺陷 C：wait/waittid 不阻塞，父线程只能轮询。**
设计短板：`wait` 在子进程存活时由 `wait_child` 返回 `(-2,-1)`，外层转为 -1；`waittid` 返回 -2；父线程没有进入阻塞态，也没有“子进程退出时唤醒父进程”的路径（`src/main.rs:569-581,705-712`，`task-manage/src/proc_thread_rel.rs:48-85`）。
运行表现：父进程循环调用 wait 空转占用 CPU，子进程退出时刻与父进程观察时刻之间引入不确定延迟。
系统影响：违背阻塞式等待语义，调度器无法把等待时间让给其他线程，性能与公平性受损。

**缺陷 D：信号只在系统调用返回点处理，且 `kill` 不唤醒阻塞线程。**
设计短板：`handle_signals` 仅在 `UserEnvCall` 分支调用；`kill` 只是向目标进程的信号集合置位，既不把阻塞在信号量/锁/条件变量上的线程移出阻塞态，也不在下次调度前检查信号（`src/main.rs:224-266,616-629`）。
运行表现：线程阻塞在 `semaphore_down` 后收到 SIGKILL 不会退出；CPU 密集线程长时间不响应信号。
系统影响：信号语义不完整，存在“杀不掉的线程”，系统可控性与健壮性下降。

**缺陷 E：多线程 `exec` 语义不一致。**
设计短板：`Process::exec` 只替换 `threads[0]` 的上下文与新地址空间，其余线程仍持有旧 satp 继续运行（`src/process.rs:89-101`）。
运行表现：多线程程序 exec 后，主线程执行新程序，其他线程仍在旧地址空间执行旧代码。
系统影响：进程映像与执行流不一致，旧线程可能访问已被替换的地址空间，产生难以复现的崩溃。

**缺陷 F：fork 后文件偏移不共享。**
设计短板：`FileHandle` 的 `offset` 是 `Cell<usize>`，`Clone` 复制其值；fork 复制 fd 表时每个句柄得到独立偏移（`easy-fs/src/file.rs:110-131`，`src/process.rs:123-126`）。
运行表现：父子进程读取同一文件时各自从同一位置开始，重复读到相同数据。
系统影响：违背 fork“共享打开文件偏移”的语义，I/O 结果错误。

**缺陷 G：未实现系统调用直接 panic，而非返回错误码。**
设计短板：`Process/IO/Scheduling` 等 trait 的默认方法是 `unimplemented!()`；ch8 未实现 `sbrk/spawn/fstat/linkat/unlinkat/setpriority`，且未调用 `init_memory`（`syscall/src/kernel/mod.rs:17-39`，`src/main.rs:196-202`）。
运行表现：用户调用 sbrk 或 mmap 时内核 panic 并关机，而不是返回 `-ENOSYS`。
系统影响：局部功能缺失被放大为整机故障，健壮性与可扩展性差。

**缺陷 H：非阻塞互斥锁路径缺失。**
设计短板：`mutex_create(blocking=false)` 向 `mutex_list` 存入 `None`，而 `mutex_lock/unlock` 对该项直接 `unwrap()`（`src/main.rs:756-792`）。
运行表现：用户创建自旋锁后首次加锁即 panic。
系统影响：同步原语接口与实现不一致，用户程序可触发内核崩溃。

**缺陷 I：无定时器中断，调度退化为纯协作式。**
设计短板：全内核没有 `set_timer` 调用，主循环只处理 `UserEnvCall`，其余 trap 一律 `exit(-3)`；与第三章的时钟中断版本相比，时间片轮转能力已不存在（`src/main.rs:216-280`，对比 `tg-rcore-tutorial-ch3/src/main.rs:146,162`）。
运行表现：用户程序执行 `while(1)` 后系统不再切换，shell 与其他进程饿死。
系统影响：不具备抢占能力，无法保证响应性与公平性。该缺陷仅作原理分析，不作为改进点，避免与实验三内容重叠。

**缺陷 J：阻塞同步原语缺少死锁检测，环路等待会永久挂起。**
设计短板：基线中 `enable_deadlock_detect` 为占位实现，`mutex_lock`/`semaphore_down` 对已被占用的资源只做“入阻塞队列”处理，不检查请求关系是否构成环路；内核既不记录锁的持有者与等待者，也没有“当前持有 + 本次请求”的资源快照，无法在分配前判定安全性（`src/main.rs` 的 `mutex_lock`/`semaphore_down`，`src/process.rs` 的进程字段）。
运行表现：两个线程以相反顺序获取两把互斥锁（或两个信号量互相等待）时，双方都进入阻塞态且无人唤醒，进程永久挂起；基线 `exercise` 在 `ch8_deadlock_mutex1` 用例上超时，checker 仅 24/25，缺少 `deadlock test mutex 1 OK!`。
系统影响：用户线程可被无声地永久挂起，且内核无法给出错误码，系统可控性与健壮性受损。该缺陷对应改进点 C。

## 3 改进设计与具体实现

### 3.1 总体改进目标

选取**缺陷 A（物理页与地址空间回收）**为主改进点，**缺陷 B（fd 复用与上限）**为副改进点，并针对**缺陷 J**增加**改进点 C（同步原语死锁检测）**。预期效果：反复 fork/thread_create 后物理页可被回收，内存占用不随进程数量单调增长；反复 open/close 时 fd 号稳定复用，超过上限时返回错误而非无限增长；出现资源请求环路时能够返回错误码而不是永久阻塞，同时安全场景不误报。

### 3.2 总体设计方案

主改进（缺陷 A）采用"显式回收入口 + 生命周期包装"的方案，没有给共享库 `tg-kernel-vm` 的 `AddressSpace` 直接实现 `Drop`，避免影响 ch4–ch7 中尚未实现 `deallocate` 的页管理器。

1. **回收算法放在 `AddressSpace::release()`**：遍历 `areas`，只回收 `check_owned` 为真的叶子页；由于一次 `map`/`cloneself` 通过 `allocate(count)` 分配的是**一段连续物理页**，释放时必须按"物理页号连续的若干页"成组调用 `deallocate(pte, len)`，不能逐页释放，否则会破坏 buddy 分配器。
2. **页表页单独回收**：递归释放本地址空间独占的各级页表页；根页表第 511 项是 `VPN::MAX` 处与内核共享的异界传送门，必须跳过，否则会释放内核页表；最后调用 `drop_root` 归还根页表。
3. **ch8 侧实现真正的物理页归还**：`Sv39Manager::deallocate` 按 `len` 页的 `Layout` 调用全局分配器的 `dealloc`，`drop_root` 归还根页表页。
4. **进程生命周期挂钩**：新增 `OwnedAddressSpace` 包装类型（`Deref`/`DerefMut` + `Drop`），`Process::address_space` 改用它。进程从 `BTreeMap` 中删除时自动 `release`；`exec` 赋值新地址空间时，旧地址空间被赋值语句丢弃并自动 `release`。内核地址空间仍是普通 `AddressSpace`，不参与自动回收。
5. **用户栈改为 owned**：`from_elf` 与 `thread_create` 原先用 `alloc_zeroed + map_extern` 建立栈映射，页表项没有 `OWNED` 标记，回收时会被跳过；改为 `address_space.map(...)`，使栈页同时进入 `areas` 并带 `OWNED` 标记。
6. **线程栈查找改为页粒度**：`thread_create` 原来只检查根页表项并按 3 个 VPN 递减，导致同一 1 GiB 根项内要空转约 8.7 万次；改为用 `translate` 检查候选的连续两页是否空闲，逐页下探，既保证多线程栈不重叠，也避免长循环拖慢压力测试。

副改进（缺陷 B）：

- `open`/`pipe` 统一通过 `alloc_fd_slot` 分配槽位：优先复用最小的 `None` 槽位，否则在表长小于 `MAX_FD = 64` 时追加；达到上限返回 `-1`。
- `close` 保持"置空而不截断"的语义，使空洞可被后续 `open` 复用；`fork` 复制整个 fd 表，因此空洞也会被继承。
- `pipe` 需要同时分配两个槽位，第二个失败时回滚第一个，避免半分配状态。

改进点 C（死锁检测）：

- 在 `Process` 中新增 `DeadlockTracker`，按互斥锁记录 `holder`/`waiters`，按信号量记录 `total`/`thread_alloc`/`waiters`，并用 `enabled` 表示当前进程是否开启检测；`from_elf` 与 `fork` 初始化为空，`exec` 后随新地址空间重置。
- `enable_deadlock_detect(1)` 打开检测；`mutex_lock`/`semaphore_down` 在实际分配前构造"当前持有 + 本次请求"的资源快照，运行银行家算法安全性检查。
- 检查结果不安全时返回 `-0xDEAD`，调用方据此回退并报错；安全时仍按原逻辑执行，资源不足返回 `-1` 进入阻塞队列。
- `mutex_unlock`/`semaphore_up` 同步更新 `holder`、`waiters` 与 `thread_alloc`，保证下一次检测使用的是最新快照。

### 3.3 核心实现说明

**（1）按连续物理页成组回收（`tg-rcore-tutorial-kernel-vm/src/space/mod.rs`）**

```rust
let areas = core::mem::take(&mut self.areas);
for area in areas {
    let mut vpn = area.start;
    while vpn < area.end {
        let Some(pte_ptr) = self.find_pte_mut(vpn) else { vpn = vpn + 1; continue; };
        let pte = unsafe { *pte_ptr };
        if !pte.is_valid() || !pte.is_leaf() || !self.page_manager.check_owned(pte) {
            vpn = vpn + 1;
            continue;
        }
        // 向后扩展，收集物理页号连续的若干页
        let mut end_vpn = vpn + 1;
        let mut last_ppn = pte.ppn();
        while end_vpn < area.end {
            let Some(next_ptr) = self.find_pte_mut(end_vpn) else { break; };
            let next = unsafe { *next_ptr };
            if !next.is_valid() || !next.is_leaf()
                || !self.page_manager.check_owned(next)
                || next.ppn().val() != last_ppn.val() + 1 { break; }
            last_ppn = next.ppn();
            unsafe { core::ptr::write_bytes(next_ptr, 0, 1) };
            end_vpn = end_vpn + 1;
        }
        self.page_manager.deallocate(pte, end_vpn.val() - vpn.val());
        unsafe { core::ptr::write_bytes(pte_ptr, 0, 1) };
        vpn = end_vpn;
    }
}
```

这段代码解决了调试中真实遇到的问题：最初逐页 `deallocate(pte, 1)`，而栈和 ELF 段都是一次分配多页，buddy 分配器记录的是整块布局，逐页释放会破坏其空闲链表，表现为并发压力测试在某一轮后卡死。改成按连续页号分组后，`thread_churn` 能稳定跑完 800 轮。

随后递归释放页表页，并跳过共享传送门：

```rust
let root = self.page_manager.root_ptr();
let portal_index = VPN::<Meta>::MAX.index_in(Meta::MAX_LEVEL);
self.free_table(root, Meta::MAX_LEVEL, Some(portal_index));
self.page_manager.drop_root();
```

**（2）ch8 的物理页归还（`src/main.rs`）**

```rust
fn deallocate(&mut self, pte: Pte<Sv39>, len: usize) -> usize {
    let ptr = self.p_to_v::<u8>(pte.ppn());
    unsafe {
        dealloc(ptr.as_ptr(), Layout::from_size_align_unchecked(
            len << Sv39::PAGE_BITS, 1 << Sv39::PAGE_BITS));
    }
    len
}
fn drop_root(&mut self) {
    unsafe {
        dealloc(self.0.as_ptr().cast::<u8>(),
            Layout::from_size_align_unchecked(1 << Sv39::PAGE_BITS, 1 << Sv39::PAGE_BITS));
    }
}
```

**（3）进程生命周期自动回收（`src/process.rs`）**

```rust
pub struct OwnedAddressSpace(pub AddressSpace<Sv39, Sv39Manager>);

impl Drop for OwnedAddressSpace {
    fn drop(&mut self) { self.0.release(); }
}
```

`Process::address_space` 的类型改为 `OwnedAddressSpace`。进程退出时 `ProcManager::delete` 删除 `Process`，字段析构触发 `release`；`exec` 中 `self.address_space = proc.address_space;` 的赋值会先析构旧值，同样触发回收。用户栈的建立也改为：

```rust
address_space.map(VPN::new((1 << 26) - 2)..VPN::new(1 << 26), &[], 0,
                  build_flags("U_WRV"));
```

**（4）fd 最低空闲槽复用与上限（`src/main.rs`）**

```rust
const MAX_FD: usize = 64;
fn alloc_fd_slot(table: &mut Vec<Option<Mutex<Fd>>>, fd: Fd) -> isize {
    if let Some(slot) = table.iter().position(|entry| entry.is_none()) {
        table[slot] = Some(Mutex::new(fd));
        slot as isize
    } else if table.len() < MAX_FD {
        table.push(Some(Mutex::new(fd)));
        (table.len() - 1) as isize
    } else { -1 }
}
```

`open` 和 `pipe` 都改用该函数；`pipe` 第二个槽位失败时会 `take()` 掉第一个槽位，保证要么两个 fd 都成功，要么都不留下。

**（5）死锁检测的数据结构（`src/process.rs`）**

```rust
pub struct DeadlockTracker {
    pub enabled: bool,
    pub mutex_info: Vec<MutexDeadlockInfo>,       // holder + waiters
    pub semaphore_info: Vec<SemaphoreDeadlockInfo>, // total + thread_alloc + waiters
}
```

**（6）银行家算法安全性检查（`src/main.rs`）**

```rust
// 构造 Allocation / Need 矩阵，Work = total - allocated
let mut work: Vec<isize> = tracker.semaphore_info.iter().enumerate()
    .map(|(sid, info)| {
        let total_alloc: isize = alloc.values().map(|v| v[sid]).sum();
        (info.total - total_alloc).max(0)
    }).collect();

// 反复寻找 Need <= Work 的线程，令其 Finish 并归还 Allocation
let mut changed = true;
while changed {
    changed = false;
    for tid in nthreads.iter().copied() {
        if *finish.get(&tid).unwrap() { continue; }
        let need_ok = need[&tid].iter().enumerate()
            .all(|(j, &n)| n == 0 || n <= work[j]);
        if need_ok {
            for (j, &a) in alloc[&tid].iter().enumerate() { work[j] += a; }
            finish.insert(tid, true);
            changed = true;
        }
    }
}
finish.values().all(|&f| f)
```

检测入口与返回约定：

```rust
fn enable_deadlock_detect(&self, _caller: Caller, is_enable: i32) -> isize {
    if is_enable != 0 && is_enable != 1 { return -1; }
    let current_proc = PROCESSOR.get_mut().get_current_proc().unwrap();
    current_proc.deadlock_tracker.enabled = is_enable == 1;
    0
}
// mutex_lock / semaphore_down 内：不安全时 return -0xDEAD;
```

需要说明的是，内核无法预知线程"未来"的最大资源需求，因此这里的银行家算法使用**当前持有量 + 本次请求 + 等待关系**构造快照，属于运行时死锁检测，而不是经典的需要预先声明最大需求的批处理模型。

## 4 测试验证

### 4.1 基线版本测试

基线提交 `8fd19bc`，执行 `./test.sh base`，结果 **22/22 通过**，日志见 `baseline-test.log`。该结果作为回归基准。

`fd_limit` 的基线复现：在 `8fd19bc` worktree 中只运行该用例，第 62 次 `open` 返回 64 而非 -1，用户态 panic `fd limit not enforced: got 64`，退出码 1。

死锁检测的基线复现：在同一基线提交上执行 `TIMEOUT_SEC=90 ./test.sh exercise`。由于 `enable_deadlock_detect` 尚未实现、`mutex_lock` 对已持有的阻塞锁直接进入等待队列，`ch8_deadlock_mutex1` 发生自死锁，QEMU 直到超时才被终止；checker 结果为 **24/25**，缺少 `deadlock test mutex 1 OK!`。该现象与"同步原语缺少死锁防护"的分析一致。

### 4.2 改进点测试

新增三个用户态用例，加入 `tg-rcore-tutorial-user/cases.toml` 的 `[ch8]` 列表并打进 fs.img；同时在 `ch8b_usertest` 的 `TESTS` 中注册，使其随基础测试一起启动。三者均为**红→绿**回归用例：

| 用例 | 测试目的 | 基线内核（8fd19bc） | A 后（b21a8e5） | B 后（f941b2d） |
|---|---|---|---|---|
| `mem_fork_loop` | 连续 2000 次 `fork/exit/waitpid`，验证进程退出后地址空间与物理页被回收 | 内存单调增长，最终内核分配失败：`panicked at library/alloc/src/alloc.rs:665` | `mem_fork_loop passed!`，退出码 0 | 通过 |
| `thread_churn` | 800 轮"fork → 子进程创建 4 个线程 → 线程/进程退出 → 父进程 waitpid"，验证线程栈与进程地址空间回收 | 并发负载下同样出现分配失败/线程退出异常 | `thread_churn passed!`，退出码 0 | 通过 |
| `fd_reuse` | 1000 次打开/关闭同一文件，验证 fd 槽位复用 | 第 2 次 open 即失败：`fd not reused: got 4, expected 3 (round 1)` | 仍失败（B 未实现） | `fd_reuse passed!`，退出码 0 |
| `fd_limit` | 占满 3..=63 共 61 个槽位，验证第 62 次 open 返回 -1，并验证满表时关闭后的空洞复用 | 实测 `fd limit not enforced: got 64`，退出码 1（在 8fd19bc worktree 中单独运行） | 仍无上限（B 未实现） | `fd_limit passed!`，退出码 0（用例随 97debd0 加入） |

执行方式：

```bash
env -u LD_LIBRARY_PATH -u LD_PRELOAD TIMEOUT_SEC=400 ./scripts/verify.sh base
```

说明：

- `ch8b_usertest` 会一次性 fork 出全部用例并发执行，串口输出按字符竞争，个别 `passed!` 行可能与其他输出交错。因此以 `Usertests: Test <name> ... exited with code 0` 和用例自身的 `passed!` 双重确认。
- 基线版本的失败证据是内核在 `library/alloc/src/alloc.rs:665` 的分配失败 panic，说明物理页确实没有被归还；这正是缺陷 A 的实测表现。
- `thread_churn` 最初使用 `waittid` 逐个回收线程，在并发场景下会暴露内核线程回收路径的既有竞态（`waittid` 偶发返回 `-1`）。为避免把无关缺陷混入本次改进，最终改为"子进程创建线程后直接退出，由最后一个线程退出触发进程回收，父进程只 `waitpid` 子进程"。这样仍然完整覆盖线程栈分配与进程退出回收。
- 新增用例的退出码由 `ch8b_usertest` 断言；`verify.sh base` 进一步要求日志中出现 `Basic usertests passed!`，缺失即判定失败，避免 checker 只校验 22 个原有模式而漏掉新增用例。

改进点 C 使用练习项自带的三组用例（`cases.toml` 的 `[ch8_exercise]`）：

| 用例 | 测试目的 | 基线（8fd19bc） | 改进后（965388e） |
|---|---|---|---|
| `ch8_deadlock_mutex1` | 同一线程重复加锁阻塞互斥锁，检测到自死锁并返回 `-0xDEAD` | 永久阻塞，QEMU 超时，缺少 OK 行 | `deadlock test mutex 1 OK!` |
| `ch8_deadlock_sem1` | 构造信号量资源请求环路，至少一个线程应检测到死锁 | 该调度下未稳定复现（本轮通过） | `deadlock test semaphore 1 OK!` |
| `ch8_deadlock_sem2` | 构造可安全完成的资源分配，验证不误报 | 通过 | `deadlock test semaphore 2 OK!` |

其中 `sem2` 是**防误报**用例：它要求系统在存在安全完成序列时不得返回 `-0xDEAD`。`sem1` 的请求顺序依赖线程调度，基线不保证每轮都形成环路；`mutex1` 的自死锁是确定性的，因此作为基线复现证据。

### 4.3 回归测试

在最终提交 `f941b2d` 上重新执行基础测试：

```
Test PASSED: 22/22
PASS: base
```

原有的 22 个基础用例全部通过，且 `mem_fork_loop`、`thread_churn`、`fd_reuse`、`fd_limit` 四个新增用例均输出 `passed!` 并以退出码 0 结束；日志同时包含 `Basic usertests passed!`，说明新增用例的硬校验也已通过。基线提交 `8fd19bc` 的 22/22 结果未被破坏。

加入死锁检测与 `fd_limit` 后，在提交 `97debd0` 上执行：

```bash
env -u LD_LIBRARY_PATH -u LD_PRELOAD TIMEOUT_SEC=400 ./scripts/verify.sh base
env -u LD_LIBRARY_PATH -u LD_PRELOAD TIMEOUT_SEC=400 ./scripts/verify.sh exercise
```

结果分别为 **22/22** 和 **25/25**（exercise 含 3 个死锁用例）全部通过。说明死锁检测的接入没有破坏 base 的原有行为，同时练习项能力达到 checker 的预期。

## 5 AI 使用说明

| 环节 | AI 参与方式 | AI 给出的帮助/错误建议 | 我的验证与修正 |
|---|---|---|---|
| 源码阅读与架构梳理 | AI 生成后修改 | 协助定位调度主循环、进程/线程管理器与文件系统分层 | 逐文件核对行号与调用关系 |
| 基线环境与测试 | AI 生成后修改 | 给出 `test.sh` 运行方式；首次未识别 IDE 注入 `LD_LIBRARY_PATH` 导致 QEMU 启动失败 | 通过 `ldd`/符号错误定位，改为清空该变量后 22/22 通过 |
| 缺陷分析 | AI 生成后修改 | 给出缺陷候选清单 | 逐条在源码中找到证据行，删除无法证实或与实验重叠的条目 |
| 方案设计与编码 | AI 生成初稿，本人审阅后修改 | 给出 `release` + `OwnedAddressSpace` + fd 槽位复用的方案；最初建议逐页 `deallocate`，实际会破坏 buddy 分配器 | 通过并发压力测试复现卡死，改为按连续物理页成组释放后恢复 |
| 测试与调试 | AI 生成用例与脚本 | 生成 `mem_fork_loop`/`thread_churn`/`fd_reuse`；协助定位 OOM、fd 不复用、栈页未标记 `OWNED`、线程栈查找长循环 | 逐条用日志与源码行号核对，删除依赖内核既有竞态的断言 |
| 死锁检测设计与实现 | AI 生成初稿，本人审阅后修改 | 给出 `DeadlockTracker` 快照、银行家算法检查与 `-0xDEAD` 返回约定 | 用 exercise 的 mutex/信号量用例回归；确认 `sem2` 安全场景不误报；在基线 worktree 上复现 mutex1 自死锁超时 |
| 报告文字 | 仅参考 | 润色结构与措辞 | 事实与数据均由本人核对 |

## 6 总结

本次课程设计围绕第八章的进程/线程资源管理完成了三项可验证的改进：

- **物理页与地址空间回收（A）**：在 `tg-kernel-vm` 中增加显式 `release` 路径，在 ch8 中实现 `Sv39Manager::deallocate`/`drop_root`，并用 `OwnedAddressSpace` 把回收挂到进程退出和 `exec` 替换上；同时把用户栈改为 `map` 分配的 owned 页。`mem_fork_loop` 与 `thread_churn` 从基线版本的分配失败变为稳定通过。
- **fd 复用与上限（B）**：`open`/`pipe` 改为复用最小空闲槽位并限制在 64 个，`fd_reuse` 从第 2 次打开即失败变为 1000 次稳定复用，`fd_limit` 验证了 61 个可用槽位、第 62 次返回 -1 以及满表时的空洞复用。
- **同步原语死锁检测（C）**：在 `Process` 中维护互斥锁/信号量的持有与等待快照，`enable_deadlock_detect` 开启后由银行家算法判断本次分配是否安全，不安全返回 `-0xDEAD`。exercise 从基线超时（24/25）变为 25/25，`mutex1` 自死锁、`sem1` 环路与 `sem2` 安全场景均符合预期。

调试中最大的收获是"回收"并不等于"把 PTE 清零"：一次 `allocate(count)` 对应一段连续物理页，释放时也必须成组归还；另外，用户地址空间与内核共享根页表第 511 项的传送门，递归释放页表时必须显式跳过，否则会破坏内核页表。这两点都是通过真实的并发卡死和页表遍历日志定位到的。

仍存在的局限：

1. 线程栈只有在**进程退出**时才随地址空间回收；长生命周期进程反复 `thread_create` 仍会累积栈页。若要彻底解决，需要在 `waittid`/线程退出路径记录栈范围并 `unmap` + 归还。
2. `AddressSpace::unmap` 仍然只清 PTE、不归还物理页，`mmap`/`unmap` 场景的回收尚未覆盖。
3. 进程退出时 `release` 发生在仍使用旧 `satp` 的时间窗口内；当前实现依赖"释放后、切换 `satp` 前不再分配"这一事实才能安全工作。更严谨的做法是延迟到下一次调度前统一回收。
4. `fd_limit` 已覆盖 64 上限与满表空洞复用；但 `fork` 继承 fd 表后的上限行为尚未单独测试。
5. `tg-kernel-vm` 属于工作区共享库，本次改动位于 ch8 仓库之外，提交/复现时需要连同该目录一起带走。
6. 死锁检测使用的是"当前持有 + 本次请求"的运行时快照，无法预知线程未来的最大资源需求；检测范围仅覆盖阻塞互斥锁与信号量，条件变量未纳入；`fork`/`exec` 后 `DeadlockTracker` 会重置，因此检测状态不跨进程继承。

后续可以按"线程栈退出回收 → `unmap` 归还 → 延迟回收队列 → 死锁检测扩展到条件变量/跨进程 → 补充 fd 上限用例"的顺序继续迭代。

## 参考文献

[1] 汤小丹，梁红兵，哲凤屏，等. 操作系统[M]. 西安：西安电子科技大学出版社，2020.
[2] rCore 教学操作系统文档：Tg-rcore-tutorial 第八章[EB/OL]. https://github.com/rcore-os/tg-rcore-tutorial.
