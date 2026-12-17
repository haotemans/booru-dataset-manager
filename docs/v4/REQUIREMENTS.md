# V4 需求对账

依据 [原始 64 项分工](../v2/AGENT_ASSIGNMENTS.md)、[V2 验收](../planning/BDM_NEXT_V2_ACCEPTANCE.md)、[V3 逐项证据](../planning/BDM_NEXT_V3_ACCEPTANCE.md)。下表只描述可定位的继承点和必须补测的范围。

| 领域和原岗位 | 已有入口 | 本轮放行前要辨明的差距 |
|---|---|---|
| 01–12，18，23 数据保护 | `ingest.rs`、`agent/tools.rs`、`editing.rs`、`workflows.rs` | 原 MCP 导入不清源；桌面移动需逐项确认、同卷保护、跨卷复核原件和 TXT 后清源。处理多提示词与离线盘；磁盘预留不能超发。删除挂起与审核回收是不同约束。 |
| 09–12，34–36 训练集 | [配方和分片](../data/DATASET_RECIPE_V1.md) | V312–318 的合成导出不替代千项混合素材、百集合单原件、四套独立文本，以及中断、撤销和导出反向污染测试。 |
| 13–17，26，32，37–38 图源 | [服务能力](../integrations/SOURCE_PROVIDERS.md) | 跨站身份不等于已获使用权；确认元数据和正文分离、多页恢复、退避、费用及授权。没有明确许可不外发、不计真实下载。 |
| 19–22，24–25 分析和资源 | 图库质量、候选检索与预览缓存 | 视觉近似不得触发永久删除。需分别核对缓存上限和外存、GPU、预览及后台竞争，不从控制器内存推断全进程。 |
| 27–40，47 桌面 | `window_chrome.rs`、`gallery/paged.rs`、`renderer.rs` | V306 全选展开、V309–311 图形启动，另验旧选择不包含新增项、1050×720 和 150/200% DPI、空白和部分失败状态、图片裁剪坐标。 |
| 41–48 人机协同 | [CLI/MCP 与 daemon](../agent-control-plane.md)、[视觉宿主](../integrations/VISION_RUN.md) | 原领取、回执、租约、人工接管沿用。复验 10 工作者与 1,000 项、强杀重启、旧图晚到与重复提交；20/100/1,000 合成样本不替代 V319–326 真实 Hydrogen 评估。 |
| 49–50 备份 | `scripts/modelscope_backup.py`、`scripts/portable_batch.py` | 路径保护与传输测试分别覆盖 Python 3.12/3.15。未决编辑、外发许可和中断的快照不能凭路径测试放行。 |
| 51–64 调试和验收 | [旧验收账本](../v2/ACCEPTANCE.md)、[V3 交接](../development/WINDOWS_DEBUG.md) | 以新 SHA 复跑；合成、Windows runner、目标实机、真实服务分列。V336–338 连续时间不可拼接。 |
