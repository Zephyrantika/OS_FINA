# 课题一：Tg-rcore-tutorial 操作系统内核分析与改进（交接说明）

本仓库只保留课题一（第八章：并发）的完整可复现代码、测试与文档。

## 目录结构

```
.
├── tg-rcore-tutorial-ch8/          # 课题一主工程（内核、测试脚本、报告、开发日志）
│   ├── src/                        # 内核源码（含三项改进）
│   ├── tg-rcore-tutorial-user/     # 本地用户态测例（含新增回归用例）
│   ├── scripts/verify.sh           # 一键测试并归档日志
│   ├── test.sh                     # 基础/练习测试入口
│   ├── report/                     # 课程设计报告、架构图、开发日志
│   └── baseline-test.log           # 基线内核实测记录
├── tg-rcore-tutorial-*/            # 13 个编译依赖 crate（path 依赖，缺一不可）
└── README.md                       # 本文件
```

> `tg-rcore-tutorial-ch8/Cargo.toml` 通过 `../tg-rcore-tutorial-*` 引用同级依赖，
> 因此这些依赖目录必须与本工程一起克隆，不能单独只拷 `tg-rcore-tutorial-ch8`。
> 其中 `tg-rcore-tutorial-kernel-vm` 包含改进 A 所需的 `AddressSpace::release()`。

## 环境要求

- Linux 或 WSL2（x86_64）
- Rust：`rustup` 安装 stable 工具链；`rust-toolchain.toml` 会自动安装
  `riscv64gc-unknown-none-elf` 目标与所需组件
- QEMU：`qemu-system-riscv64`（Ubuntu/Debian：`sudo apt install qemu-system-misc`；
  macOS：`brew install qemu`）
- 网络：首次测试会自动执行 `cargo install tg-rcore-tutorial-checker`

## 复现步骤

```bash
git clone https://github.com/Zephyrantika/OS_FINA.git
cd OS_FINA/tg-rcore-tutorial-ch8

# 基础测试：期望 22/22
./scripts/verify.sh base

# 练习测试（死锁检测）：期望 25/25
./scripts/verify.sh exercise
```

`verify.sh` 会自动清除 IDE 注入的 `LD_LIBRARY_PATH`/`LD_PRELOAD`，并把完整输出写入
`tg-rcore-tutorial-ch8/logs/`。也可以直接运行 `cargo run` 或 `cargo run --features exercise`。

## 预期结果

| 测试 | 通过标准 |
|---|---|
| `verify.sh base` | `Test PASSED: 22/22`，日志含 `Basic usertests passed!` 与 `fd_limit passed!`，退出码 0 |
| `verify.sh exercise` | `Test PASSED: 25/25`，日志含 `deadlock test mutex 1 OK!`、`deadlock test semaphore 1 OK!`、`deadlock test semaphore 2 OK!` |

## 改进点与对应验证

| 改进 | 内容 | 验证用例 |
|---|---|---|
| A | 进程退出/exec 时回收物理页与页表 | `mem_fork_loop`（2000 次 fork/exit/waitpid）、`thread_churn`（800 轮 × 4 线程） |
| B | 文件描述符复用最小空闲槽位，上限 64 | `fd_reuse`（1000 次 open/close 复用 fd=3）、`fd_limit`（第 62 次 open 返回 -1） |
| C | 基于银行家算法的同步原语死锁检测 | `ch8_deadlock_mutex1`、`ch8_deadlock_sem1`、`ch8_deadlock_sem2` |

## 文档

- 课程设计报告：`tg-rcore-tutorial-ch8/report/report-v1.md`
- 架构图：`tg-rcore-tutorial-ch8/report/figures/fig2-1-architecture.svg`
- 开发日志（Word）：`tg-rcore-tutorial-ch8/report/操作系统课程设计开发日志.docx`
- 基线失败证据：`tg-rcore-tutorial-ch8/baseline-test.log`
