# BDM 仓库代理指引

## 编译与交付

- 禁止在用户个人电脑安装或保留 Rust 开发工具链（`rustup`、`cargo`、`rustc` 等）。日常编译、格式检查、测试和调试可在 Codex Web 隔离云端执行环境完成；禁止提交本地或云端编译缓存与产物。
- Windows 正式构建及交付必须走 GitHub Actions 的 `.github/workflows/ci.yml`（Rust CI）。仅向获准的工程分支推送，禁止直接向 main 推送或未经确认合并 main。云端 Linux 构建不替代 Windows 正式构建或真实桌面验收。
- 用 `gh run list --workflow ci.yml --commit <SHA>` 查找本次提交对应的运行，再用 `gh run watch <RUN_ID> --exit-status` 等待结束。失败时用 `gh run view <RUN_ID> --log-failed` 检查并修复相关问题，验证修复提交对应的运行。
- `build-windows` 使用 `cargo build --release --locked -p bdm-desktop -p bdm-agent` 编译 `bdm-desktop.exe` 与 `bdm.exe`。产物名称为 `bdm-desktop-windows`。完成后提供提交 SHA、运行链接以及产物链接，并报告 Windows 构建和其余 CI 检查各自的结果。
- 反重力的无界面操作使用 `bdm.exe mcp-serve`。魔搭中转使用 `scripts/modelscope_mcp.py`。配置见 [反重力 MCP 文档](docs/integrations/ANTIGRAVITY_MCP.md)。
- Token、本机 `config/modelscope.json`、`.env`、生产图库和 SQLite 数据留在本机。CI 验证使用测试数据。真实魔搭账号和图库传输需另行验证。
- 保持工作区与工程目录整洁：不在仓库中遗留临时文件、调试脚本、缓存或无用产物；任务结束后及时清理临时改动与残留文件，确保目录结构清晰、与 `.gitignore` 规范一致。
