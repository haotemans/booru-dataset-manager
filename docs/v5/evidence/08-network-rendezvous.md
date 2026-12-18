# V5 Windows CI：下载与去重并发测试的同步交接

## 根因与范围

- [PR #120 Windows 任务 154529235095（运行 50117131732）](https://github.com/haotemans/booru-dataset-manager/actions/runs/50117131732/job/154529235095)检出的合并提交是 `327bea1e2e89f14d02b34613be616d4aba9ceb41`。基础设施组 492 通过、1 失败、21 跳过。
- 唯一失败是 `workflow_tests::network_download_overlaps_dual_signal_dedup_and_preserves_source_reuse`。日志先记录模拟下载线程在 `workflow_tests.rs:1117` 等待 `proceed` 超时而 panic，随后主线程在 1203 行断言 `completed.try_recv()` 必须为空时失败。主线程只能在三次独立恢复/实际扫描，以及显式配对删除之后，发出继续传输的信号。旧版测试意外要求这一组真实数据库/文件操作必须在模拟下载线程的 10 秒时限内完成。
- V4 集成 `465a40bf9282097e56752b4b4f20fc144ffdcef7`、上述失败提交与实际修复基线 V5 集成 `6653ceef6bf96aef2ccdce0b72f3b029962212b1` 的这个测试文件均为同一 Git blob `9fb4f901c337a9936544e8e2317329d38dd17a4a`。这是既有测试夹具的固定时限，不是 #120 的报告文件引入的业务行为。

## 修复

仅改测试：模拟下载在真实导入线程中通知“已到下载”，随后等待协调线程的释放事件；若协调线程先失败，发送端析构，下载线程醒来并返回取消，不写文件。协调线程保持验证释放前无导入回执，释放后验证成功并 join。仍保留两个真实 SQLite 连接、三种工作流、原文件与侧车字节校验、双信号候选与显式删除前置、来源与外键检查。未延长原启动 5 秒和释放后完成 10 秒的 watchdog，无新增 sleep，无真实网络与模型，也不修改任何生产超时策略。

## 复核

```sh
cargo test --locked -p bdm-infrastructure --lib \
  workflow_tests::network_download_overlaps_dual_signal_dedup_and_preserves_source_reuse -- --exact
cargo fmt --all -- --check
git diff --check
```

Linux 精确测试 1/1（2.24 秒）；另用两个逻辑 CPU、最多六个并发测试进程、共享隔离 HOME 重跑，18/18（进程端到端约 1.31–5.03 秒）。同样使用合成图像和无窗口 Rust 测试，不是 Windows 时长。此改动不能替代修复后 Windows CI，更不能宣称冻结候选已满足同一 SHA 三次 Windows 通过。
