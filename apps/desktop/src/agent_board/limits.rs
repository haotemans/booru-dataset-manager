//! Caps are entered as decimal dollars. Never round a user-entered limit.
use super::Batch;
use crate::theme::{AMBER, DANGER, MUTED};
use bdm_infrastructure::agent::budget::Limits;
use eframe::egui;

pub(crate) fn usd(value: u64) -> String {
    format!("{}.{:06}", value / 1_000_000, value % 1_000_000)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

pub(crate) fn amount(input: &str) -> Option<u64> {
    let (whole, part) = input.split_once('.').unwrap_or((input, ""));
    if (whole.is_empty() && part.is_empty())
        || part.len() > 6
        || !whole
            .bytes()
            .chain(part.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?
    };
    let fraction = format!("{part:0<6}").parse::<u64>().ok()?;
    whole
        .checked_mul(1_000_000)?
        .checked_add(fraction)
        .filter(|&n| i64::try_from(n).is_ok())
}

pub(super) struct Editor {
    revision: u64,
    calls: String,
    dollars: String,
    confirm: bool,
}

impl Editor {
    fn new(limits: Limits) -> Self {
        Self {
            revision: limits.revision,
            calls: limits.calls.map(|n| n.to_string()).unwrap_or_default(),
            dollars: limits.microusd.map(usd).unwrap_or_default(),
            confirm: false,
        }
    }

    fn parse(&self) -> Option<Limits> {
        let calls = self.calls.trim();
        let dollars = self.dollars.trim();
        Some(Limits {
            revision: self.revision,
            calls: if calls.is_empty() {
                None
            } else {
                Some(calls.parse().ok()?)
            },
            microusd: if dollars.is_empty() {
                None
            } else {
                Some(amount(dollars)?)
            },
        })
    }
}

pub(super) fn can_limit(batch: &Batch) -> bool {
    batch.job.is_some() && (batch.key > 0 || matches!(batch.label.as_str(), "curate" | "annotate"))
}

pub(super) fn show(
    ui: &mut egui::Ui,
    batch: &Batch,
    edit: &mut Option<Editor>,
    live: bool,
) -> Option<Limits> {
    if !can_limit(batch) {
        return None;
    }
    let bill = &batch.billing;
    let current = bill.limits;
    ui.horizontal_wrapped(|ui| {
        let calls = current.calls.map_or_else(
            || format!("调用 {} 次", bill.attempts),
            |n| format!("调用 {} / {n} 次", bill.attempts),
        );
        ui.label(calls);
        if let Some(max) = current.microusd {
            ui.label(format!("上限 {} 美元", usd(max)));
        }
        if bill.reserved_microusd > 0 {
            ui.label(format!("在途预留 {} 美元", usd(bill.reserved_microusd)));
        }
        if bill.pending_microusd > 0 {
            ui.colored_label(AMBER, format!("待核对 {} 美元", usd(bill.pending_microusd)));
        }
        if bill.missing_bounds > 0 || bill.exceeded_quote {
            ui.colored_label(AMBER, "费用无法核实");
        } else if let Some(remaining) = bill.remaining() {
            ui.label(format!("可用 {} 美元", usd(remaining)));
        }
        if live
            && matches!(batch.state.as_str(), "running" | "queued" | "paused")
            && edit.is_none()
            && ui.button("设置本批上限").clicked()
        {
            *edit = Some(Editor::new(current));
        }
    });
    ui.colored_label(
        MUTED,
        "仅限 BDM 视觉桥接调用。外部 Agent 自带模型和 Google 筛选单独计算。",
    );
    let editor = edit.as_mut()?;
    let mut cancel = false;
    let mut save = None;
    ui.horizontal_wrapped(|ui| {
        ui.label("调用次数");
        let calls = ui.add(
            egui::TextEdit::singleline(&mut editor.calls)
                .desired_width(90.0)
                .hint_text("不限"),
        );
        ui.label("金额（美元）");
        let money = ui.add(
            egui::TextEdit::singleline(&mut editor.dollars)
                .desired_width(110.0)
                .hint_text("不限"),
        );
        if calls.changed() || money.changed() {
            editor.confirm = false;
        }
        if let Some(next) = editor.parse() {
            if next.revision != current.revision {
                ui.colored_label(AMBER, "限额已变化，请取消后重新打开。");
            } else if editor.confirm {
                if ui
                    .add_enabled(live, egui::Button::new("确认生效"))
                    .clicked()
                {
                    save = Some(next);
                }
            } else if ui
                .add_enabled(live && next != current, egui::Button::new("应用"))
                .clicked()
            {
                editor.confirm = true;
            }
        } else {
            ui.colored_label(DANGER, "次数须为非负整数，金额最多六位小数。");
        }
        cancel = ui.button("取消").clicked();
    });
    if editor.confirm {
        ui.colored_label(AMBER, "留空将取消对应上限。已发出的请求仍计入本批。");
    } else if !editor.dollars.trim().is_empty() {
        ui.colored_label(
            MUTED,
            "启用金额限制后，未承诺单次费用上限的模型将停止新增调用。",
        );
    }
    if cancel || save.is_some() {
        *edit = None;
    }
    save
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_caps_are_exact_and_blank_is_distinct_from_zero() {
        for value in [0, 1, 101, 1_500_000, 42_000_000, i64::MAX as u64] {
            assert_eq!(amount(&usd(value)), Some(value));
        }
        for bad in ["", ".", "1.2345678", "-1", "1e3", "1.2.3", "99999999999999"] {
            assert_eq!(amount(bad), None);
        }
        let mut editor = Editor::new(Limits::default());
        assert_eq!(editor.parse(), Some(Limits::default()));
        editor.dollars = "0".into();
        editor.calls = "0".into();
        let parsed = editor.parse().unwrap();
        assert_eq!((parsed.calls, parsed.microusd), (Some(0), Some(0)));
    }
}
