# 精品筛选与人工纠正（curation_v1）

结构化筛选是现有逐图审查的**可选**增强，不启动视觉模型、不上传原图，也不替代真实视觉评估。已有任务、单图外发授权、Google 预算、完整预览、裁剪证据与审核权限继续生效。旧客户端不传 `curation` 仍能处理普通图片；不能用旧式评估覆盖当前版本的结构化审核。

## 提交

在既有 `curate` Job 中使用 `work_next` 领取一张图并实际检查返回的完整预览。复制返回的 `work`（不要复制包含多余字段的 `claim.items[]`），加新的 `request_id`，将下例替换为实际观测后作为 `payload` 交给 CLI `work_assess` 或 MCP `bdm_work_assess`。复合操作放在 `work_finish.payload.assessment`；独立 MCP `bdm_assess` 另需先用同一会话完整看图，再提供 `media_id` 和 `expected_sha256`。以下是协议示例，不是模型输出或真实样本。

```json
{
  "model": "unknown",
  "decision": "keep",
  "style": "ink comic",
  "retained_elements": [],
  "reason": "The panels have clean silhouettes, separate actions and consistent lighting.",
  "curation": {
    "artwork_type": "high_quality_comic",
    "confidence": 0.92,
    "scores": {
      "completion": 86, "technical_quality": 83, "anatomy": null,
      "composition": 85, "aesthetics": 82, "clarity": 90,
      "detail_quality": 77, "training_value": 84
    },
    "strengths": ["Readable silhouettes across panels"],
    "defects": [],
    "suitable_for": ["foundation", "grounding"],
    "watermarks": []
  }
}
```

- `bdm schema work_assess` 列出作品类型、训练用途、水印类型和影响。可辨认依据才评分，未知留空。原有 0–10 字段可省略；若同传，须与对应 0–100 字段一致。数值范围、用途去重、文字长度与坐标由本地校验；不合法的写入可在当前有效租约内换请求 ID 更正。
- `watermarks: []` 表示确认没有，`null` 表示未知。每个标记分别给出当前整幅画面归一化框，例如 `{"kind":"signature","impact":"retained","bbox":[840,910,975,980]}`。画内对白或装饰字不算水印，仍走文字标注。最终签名、标志与其他水印须分别在 `retained_elements` 声明为 `signature`、`logo`、`watermark`，标注时仍须提供对应区域。
- 可安全改善的边缘干扰才用 `edge_crop` 和 `crop_candidate:true`。必须按原协议看原生预览、应用后重新检查实际画面或选择原图，再提交最终证据。不可确认时不提裁剪，直接 `defer`。

## 读取与解释结果

只依据服务端实际返回的 `decision`、`curation_route` 与 `next_stage` 继续。即使客户端建议通过，复合请求也可能只保存审核，不执行标注。

| 队列 | 含义 |
|---|---|
| premium | 最终 keep；只有显式申请通用用途、提供观察依据且质量门槛通过时才授予现有通用训练许可。 |
| special_use | 保留 `eligible_for` 的特殊用途建议，例如草图配对、表情合集；全局 defer，避免被旧导出当作通用精品。需另行批准后才可导出。 |
| human_review | 不确定、质量冲突、遮挡或人工待判；不会自动移入删除队列。 |
| crop | 等待按原协议预览、确认和最终复核。 |
| reject_review | 高置信度、明确缺陷与低分依据、无其他用途的明确拒绝建议；只进入既有审核，不删文件，不自动回收。 |
| feedback | 桌面人工覆盖的当前记录。保留原始判断、有效判断、人工结论与纠正类型，另有逐次审计；同一决定重复点击不重复记样本。 |

v1 是未校准的保守门槛，不是实测准确率。置信度低于 0.8、水印不明或压住主体均待判。通用准入要求完成度 ≥75、训练价值 ≥70、美学 ≥75、技术质量/构图/清晰度均 ≥65；可判的结构和细节不能低于 50。低完成度漫画、未完成稿和过程稿不作为通用精品；不能仅凭作品类型判删。拒绝复核要求置信度 ≥0.9、至少一项低于 65 且有缺陷依据，差分、过程和表情/角色合集受保护。若任务另启用旧版插画预筛选，预筛先执行，未进入正式评估的工作只在 Job 留下筛选原因。

只读 CLI 示例（替换为本机绝对路径），MCP `bdm_list_media` 传同一 JSON：

```sh
echo '{"curation_queue":"human_review","after_id":0,"limit":12}' | bdm list --catalog ABS_DB --project-root ABS_PROJECT --library-root ABS_LIBRARY --input -
```

可选 `collection_id` 精确限定范围。按媒体 ID 递增，每次最多检查 128 条审核记录、返回 24 条，跳过陈旧 SHA、逻辑回收及待物理删除记录。**即使本页为空，只要 next_after_id 非空就以它为 after_id 继续。** 这不是冻结快照；并发更新时按事件游标刷新。反馈只展示当前版本的最后一次纠正，不能据单个样本推广为全局规则。
