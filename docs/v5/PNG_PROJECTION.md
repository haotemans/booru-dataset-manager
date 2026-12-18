# 无损于源文件的 PNG 临时缩放预览

这是离线工程入口，不是入库策略，也不修改用户的 PNG。调用者必须指定输入和一个已存在、私有、获准暂存的本地目录；不默认使用系统临时盘：

```sh
cargo run --locked -p bdm-infrastructure --example png_projection -- 合成测试图.png /已授权的暂存目录
cargo test --locked -p bdm-infrastructure --lib png_projection -- --nocapture
```

输入不足或等于 2048² 像素时，校验整份数据后报告原件 SHA-256，不重新编码。超限时，按面积预算等比缩小一次；不裁剪，不填桶，不设 2048 长边上限。核心接口把已复验的临时 PNG 以只读数据流交给回调。示例只显示源和临时结果的尺寸、字节数、SHA-256，不落盘交付副本。候选只在所选目录临时写入；不写图库、导出清单或原件清理回执。已有的每用户卷预算账本会记录可复用租约槽位，并非零磁盘写入。不保证变小的像素一定能节约物理存储。

支持无附加块的非隔行单帧 8 位真彩 RGB/RGBA PNG。拒绝有色彩配置（包括 sRGB、ICC、gAMA）、EXIF、动画、文本、未知块、索引色或高位深的图片，不声称这些语义已迁移。对未标色的样本按像素覆盖面积进行预乘 alpha 加权，再转回直通 alpha，不假定线性光空间；透明像素的隐藏 RGB 不作为原始证据保存。原件保持不变。

单次只接受最多 64 MiB 编码输入、四千万像素、边长最多 32768；进程内复用大图预览互斥锁。编码源快照限长，解码及重采样逐行执行，使用两行横向累加器和一行输出，不分配完整原始像素帧。生成后从临时文件重新解码，核对尺寸、通道与每行像素的 SHA-256，并单独计算编码文件哈希。磁盘或解码失败直接报错，不写图库。仅对这个临时候选复用既有 volume_budget 账本，不代表生产入库预算已经接通。候选文件写入的硬上限为原始输出扫描行字节数（含滤镜字节）加 12.5% 及 64 KiB，再额外预留 64 KiB 并按文件系统分配单位向上取整；不依赖 PNG 压缩率。格式将来变更而触及上限时直接失败。每个候选有自己独立的卷租约，文件关闭后归还；CPU 许可在回调前归还。容量检查不能约束其他应用的写入。未超限、不需要缩放的输入不创建输出、不预留候选空间。

暂存目录由受信任的调用方在授权时选定，不接受作品元数据指定的路径，不创建缺失目录、不回退到其他磁盘。Linux 在已打开的目录句柄下创建并核查匿名文件；Windows 先用 [GetDriveTypeW](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getdrivetypew) 查询盘符根的实际驱动器类型，拒绝 UNC、映射网络盘、未就绪盘、只读盘及未知驱动器；随后用 [QueryDosDeviceW](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-querydosdevicew) 核对盘符和 [卷 GUID](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumenameforvolumemountpointw) 指向同一个设备，拒绝 SUBST 等指向子目录的盘符，再固定该本地卷 GUID。拒绝直接选择卷根、任何重解析点或不明确的路径组件，验证后只用卷 GUID 路径暂存。临时文件按关闭删除（待 Windows 实测）。不支持句柄锚定的文件系统会报错，不应静默改走系统盘。目录权限应由调用方保证；此接口不授予图库写入、原件清理、输出发布或传输权限。没有实现取消、UI、原件清理或生产入库。

几何函数沿用已有几何预检变更 0e4be96，避免不同入口采用不同像素约束。未合并或启用 #124 的下载入库流程。例程和合成数据不代替 Windows 实机验证、训练画质对比或真实节省量。


双挂载点的 Linux 复验需要两个已授权且可写、设备 ID 不同的现有目录。测试只在各目录下建立一次性夹具，不使用真实图库；内存文件系统与磁盘文件系统可以验证卷归属，但不能替代 Windows 双物理盘实机测试：

```sh
BDM_TEST_PNG_SOURCE_VOLUME=/受控目录A BDM_TEST_PNG_STAGE_VOLUME=/受控目录B \
  cargo test --locked -p bdm-infrastructure --lib real_separate_linux_mounts -- --ignored --nocapture
```
