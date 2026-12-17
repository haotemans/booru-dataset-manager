//! A sheet is an interpretation of final-image instances, not a request to
//! split the original or to duplicate all of the per-person annotation fields.
use super::{SubjectInstance, TrainingAnnotation};
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpressionCell {
    /// References a unique visible region in training.instances, not a name.
    pub instance_id: String,
    /// Visible expression only; do not infer intent or backstory.
    pub expression: String,
    /// Optional action when visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

/// Form bands of overlapping projections, not equal-width/equal-height guesses.
/// Exact adjacent integer edges belong to separate bands.
fn bands(items: &[SubjectInstance], axis: usize) -> (usize, Vec<usize>) {
    let mut order: Vec<_> = (0..items.len()).collect();
    order.sort_unstable_by_key(|&i| items[i].bbox_1000_xyxy[axis]);
    let mut ids = vec![0; items.len()];
    let mut boundary = 0;
    let mut count = 0;
    for i in order {
        let bbox = items[i].bbox_1000_xyxy;
        if count == 0 || bbox[axis] >= boundary {
            count += 1;
        }
        boundary = boundary.max(bbox[axis + 2]);
        ids[i] = count - 1;
    }
    (count, ids)
}

impl TrainingAnnotation {
    /// Derive a regular layout only for a complete rectangle of separated
    /// cells. Do not invent missing cells or unsafe crops for irregular sheets.
    /// The server calls this only for validated, SHA-bound final instances.
    pub(crate) fn expression_layout(&self) -> Option<Value> {
        let count = self.expression_sheet.len();
        if !(2..=64).contains(&count) || count != self.instances.len() {
            return None;
        }
        let (rows, y) = bands(&self.instances, 1);
        let (columns, x) = bands(&self.instances, 0);
        let mut order = vec![""; count];
        let complete = rows * columns == count
            && self.instances.iter().enumerate().all(|(i, item)| {
                let slot = &mut order[y[i] * columns + x[i]];
                if !slot.is_empty() {
                    return false;
                }
                *slot = item.instance_id.as_str();
                true
            });
        let same = self
            .instances
            .iter()
            .all(|s| s.character_tag.is_some())
            .then(|| {
                self.instances
                    .iter()
                    .all(|s| s.character_tag == self.instances[0].character_tag)
            });
        Some(json!({
            "layout": if complete { "grid" } else { "irregular" },
            "rows": complete.then_some(rows),
            "columns": complete.then_some(columns),
            "row_major_instance_ids": complete.then_some(order),
            "cell_count":count,
            "same_character": same,
            "source": "submitted_final_boxes",
            "split_requires_visual_review": true
        }))
    }
}
