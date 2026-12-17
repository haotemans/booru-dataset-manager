# 云团图标

按用户选定的柔和配色与眨眼抱照片造型重绘。Windows 与桌面窗口共用这组六档透明 RGBA8 PNG。

| 像素 | 造型 | 预览 |
| --- | --- | --- |
| 16、32 | 简化头像，突出猫耳和眨眼表情 | ![16](16.png) ![32](32.png) |
| 48、64 | 半身，放大手中的照片 | ![48](48.png) ![64](64.png) |
| 128、256 | 完整坐姿与云朵鞋 | ![128](128.png) ![256](256.png) |

替换时保留尺寸、透明背景及文件名，每张不超过 1 MiB。运行 `cargo test --locked -p bdm-desktop --test brand_icon` 检查六档资源和 ICO 目录。

构建脚本在构建目录生成多尺寸 ICO。Windows MSVC 构建用 Windows SDK 的 `rc.exe` 将其嵌入 `bdm-desktop.exe`。eframe 启动时读取一次 64px 图标。无需提交生成的 ICO、RES 或构建缓存。

Windows 自绘标题栏仍占 40 个逻辑像素。左侧 22 个逻辑像素的图标按实际像素宽度选择 32、48 或 64px 原图，每个 egui 上下文按档位缓存纹理；图标不新增交互区，不挡住拖动和双击。运行 `cargo test --locked -p bdm-desktop window_chrome::` 检查绘制像素、DPI 切换和标题栏命令。无窗口事件验证不替代 Windows 实机检查。
