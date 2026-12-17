# 云团图标接入

最终云团原画尚未确认，仓库未使用替代角色。缺少整套资源时保留原来窗口图标和 EXE 行为。

取得用户确认的六张透明 RGBA8 静态 PNG 后，分别以像素边长命名放在本目录：`16.png`（极简头像）、`32.png`（头像）、`48.png`（简化身体）、`64.png`（简化造型）、`128.png` 和 `256.png`（完整抱照片造型）。每张不超过 1 MiB。部分缺失或尺寸错误会阻止发布，不自动拉伸。

运行 `cargo test --locked -p bdm-desktop --test brand_icon`。构建脚本只在整套 PNG 提供后生成多尺寸 ICO，并在原生 Windows MSVC 构建时用 Windows SDK 的 `rc.exe` 嵌入桌面程序。eframe 启动时只读取一次 64px 图标。无需提交生成的 ICO、RES 或构建缓存。正式 Windows 包仍以仓库 GitHub Actions 为准；合成单元测试不等于真实图标、任务栏或缩放验收。
