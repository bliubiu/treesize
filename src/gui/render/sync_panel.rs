//! 「对比」页里的同步面板：生成计划 → 逐条勾选 → 二次确认 → 后台执行。
//!
//! 设计取舍：
//! - 计划复用页面上已有的目录对比结果，只做纯计算，点「生成计划」立刻出表；
//! - 执行走后台线程，逐条动作通过 channel 回报，UI 只刷新进度，不卡界面；
//! - 写盘前必须过二次确认弹窗，默认 dry-run 语义（只看计划不动手）。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use eframe::egui::{self, RichText};

use crate::application::dir_diff_service::DirDiffService;
use crate::application::sync_service::SyncService;
use crate::domain::diff::DirDiffResult;
use crate::domain::sync::{
    build_plan, ConflictPolicy, DeleteMode, ExecuteOptions, OnError, OpResult, PlannedOp, RiskLevel, SafetyPolicy,
    SyncMode, SyncPlan, SyncReport, SyncSink,
};
use crate::domain::value_objects::ByteSize;
use crate::gui::theme::ThemeColors;
use crate::infrastructure::volume_usage::free_bytes_at;
use crate::infrastructure::{Blake3Hasher, FsEntrySource, FsSyncSink};

enum ExecMessage {
    Op(OpResult),
    Done(SyncReport),
}

/// 同步面板状态
pub struct SyncPanel {
    pub open: bool,
    pub mode: SyncMode,
    pub delete_mode: DeleteMode,
    pub conflict: ConflictPolicy,
    pub force: bool,
    pub allow_empty_source: bool,
    pub allow_type_replace: bool,
    pub verify: bool,
    pub on_error: OnError,
    pub plan: Option<SyncPlan>,
    pub checked: Vec<bool>,
    pub plan_error: Option<String>,
    pub executing: bool,
    progress: Vec<OpResult>,
    rx: Option<Receiver<ExecMessage>>,
    pub report: Option<SyncReport>,
    cancel: Arc<AtomicBool>,
    confirm_open: bool,
}

impl Default for SyncPanel {
    fn default() -> Self {
        Self {
            open: false,
            mode: SyncMode::Update,
            delete_mode: DeleteMode::Trash,
            conflict: ConflictPolicy::Skip,
            force: false,
            allow_empty_source: false,
            allow_type_replace: false,
            verify: false,
            on_error: OnError::Continue,
            plan: None,
            checked: Vec::new(),
            plan_error: None,
            executing: false,
            progress: Vec::new(),
            rx: None,
            report: None,
            cancel: Arc::new(AtomicBool::new(false)),
            confirm_open: false,
        }
    }
}

impl SyncPanel {
    pub fn reset_plan(&mut self) {
        self.plan = None;
        self.checked.clear();
        self.plan_error = None;
        self.report = None;
        self.progress.clear();
    }

    fn policy(&self) -> SafetyPolicy {
        SafetyPolicy {
            allow_empty_source: self.allow_empty_source,
            force: self.force,
            allow_type_replace: self.allow_type_replace,
            conflict: self.conflict,
        }
    }
}

/// 渲染同步窗口（由 `render_compare` 调用）
pub fn render_sync_window(
    ctx: &egui::Context,
    panel: &mut SyncPanel,
    dir: Option<&DirDiffResult>,
    source: &Path,
    target: &Path,
    theme: &ThemeColors,
) {
    poll_execution(panel, ctx);
    if !panel.open {
        return;
    }

    let mut open = panel.open;
    egui::Window::new("同步到目标")
        .open(&mut open)
        .resizable(true)
        .default_size([980.0, 560.0])
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!("{} → {}", source.display(), target.display()))
                    .color(theme.text_secondary)
                    .small(),
            );
            ui.add_space(4.0);
            let before = (
                panel.mode,
                panel.delete_mode,
                panel.conflict,
                panel.force,
                panel.allow_empty_source,
                panel.allow_type_replace,
                panel.verify,
            );
            render_options(ui, panel, theme);
            // 选项一变，旧计划即失效，避免"按旧策略看、按新策略执行"
            if before
                != (
                    panel.mode,
                    panel.delete_mode,
                    panel.conflict,
                    panel.force,
                    panel.allow_empty_source,
                    panel.allow_type_replace,
                    panel.verify,
                )
            {
                panel.reset_plan();
            }
            ui.separator();

            if panel.plan.is_none() {
                ui.add_space(8.0);
                let can_plan = dir.is_some();
                if ui.add_enabled(can_plan, egui::Button::new("生成同步计划")).clicked() {
                    if let Some(result) = dir {
                        build(panel, result, source, target);
                    }
                }
                if !can_plan {
                    ui.label(RichText::new("请先在「文件夹」模式下完成一次对比").color(theme.text_dim));
                }
                if let Some(error) = &panel.plan_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(error).color(theme.danger));
                }
                return;
            }

            render_plan_table(ui, panel, theme);
            ui.separator();
            render_actions(ui, panel, theme);
            if panel.report.is_some() || panel.executing || !panel.progress.is_empty() {
                render_progress(ui, panel, theme);
            }
        });
    panel.open = open;

    render_confirm(ctx, panel, theme);
}

fn render_options(ui: &mut egui::Ui, panel: &mut SyncPanel, theme: &ThemeColors) {
    // 第一行：同步模式与删除方式
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("模式").color(theme.text_secondary));
        ui.selectable_value(&mut panel.mode, SyncMode::Update, "update（只补新增/变更）");
        ui.selectable_value(&mut panel.mode, SyncMode::Mirror, "mirror（完全一致，含删除）");

        ui.add_space(16.0);
        ui.label(RichText::new("删除方式").color(theme.text_secondary));
        ui.selectable_value(&mut panel.delete_mode, DeleteMode::Trash, "回收站");
        ui.selectable_value(&mut panel.delete_mode, DeleteMode::Permanent, "永久删除");
    });

    // 第二行：四个安全阀独立成组，避免与裁决选项挤在同一行导致文字紧贴
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("安全阀").color(theme.text_secondary));
        ui.checkbox(&mut panel.verify, "复制后哈希复核");
        ui.checkbox(&mut panel.force, "放行超阈值删除");
        ui.checkbox(&mut panel.allow_empty_source, "允许源为空");
        ui.checkbox(&mut panel.allow_type_replace, "允许类型冲突先删后建");
    });

    // 第三行：冲突裁决与失败处理各自成组，组间留白
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("目标更新时").color(theme.text_secondary));
        ui.selectable_value(&mut panel.conflict, ConflictPolicy::Skip, "跳过");
        ui.selectable_value(&mut panel.conflict, ConflictPolicy::NewerWins, "以源覆盖");

        ui.add_space(16.0);
        ui.label(RichText::new("失败处理").color(theme.text_secondary));
        ui.selectable_value(&mut panel.on_error, OnError::Continue, "继续");
        ui.selectable_value(&mut panel.on_error, OnError::Stop, "停止");
    });

    if panel.mode == SyncMode::Mirror {
        ui.label(
            RichText::new("mirror 会删除目标端多余条目；删除默认进回收站，可还原")
                .color(theme.warn)
                .small(),
        );
    }
}

fn build(panel: &mut SyncPanel, result: &DirDiffResult, source: &Path, target: &Path) {
    let available = free_bytes_at(target);
    match build_plan(source, target, result, panel.mode, panel.policy(), available) {
        Ok(plan) => {
            panel.checked = vec![true; plan.ops.len()];
            panel.plan = Some(plan);
            panel.plan_error = None;
            panel.report = None;
            panel.progress.clear();
        },
        Err(error) => {
            panel.plan = None;
            panel.checked.clear();
            panel.plan_error = Some(error.to_string());
        },
    }
}

fn render_plan_table(ui: &mut egui::Ui, panel: &mut SyncPanel, theme: &ThemeColors) {
    let Some(plan) = &panel.plan else { return };
    let summary = plan.summary;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("建目录 {}", summary.create_dirs)).color(theme.text_secondary));
        ui.label(
            RichText::new(format!(
                "复制 {}（{}）",
                summary.copy_files,
                ByteSize(summary.copy_bytes)
            ))
            .color(theme.accent),
        );
        ui.label(RichText::new(format!("删除 {} 项", summary.delete_files + summary.delete_dirs)).color(theme.danger));
        ui.label(RichText::new(format!("类型替换 {}", summary.replace_types)).color(theme.warn));
        ui.label(RichText::new(format!("冲突 {}", summary.conflicts)).color(theme.warn));
        if summary.deletes_require_force {
            ui.label(RichText::new("⚠ 删除超阈值，需勾选「放行超阈值删除」").color(theme.danger));
        }
    });

    let ops = &plan.ops;
    if ops.is_empty() {
        ui.add_space(10.0);
        ui.label(RichText::new("两侧已一致，没有需要执行的条目").color(theme.success));
        return;
    }

    ui.horizontal(|ui| {
        if ui.button("全选").clicked() {
            panel.checked.iter_mut().for_each(|c| *c = true);
        }
        if ui.button("全不选").clicked() {
            panel.checked.iter_mut().for_each(|c| *c = false);
        }
        let selected = panel.checked.iter().filter(|c| **c).count();
        ui.label(
            RichText::new(format!("已选 {selected} / {}", ops.len()))
                .color(theme.text_dim)
                .small(),
        );
        if !plan.conflicts.is_empty() {
            ui.label(
                RichText::new(format!("另有 {} 条冲突留在目标不动", plan.conflicts.len()))
                    .color(theme.warn)
                    .small(),
            );
        }
    });

    ui.add_space(2.0);
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 8.0;
    egui::ScrollArea::vertical()
        .id_salt("sync-plan-table")
        .max_height(280.0)
        .auto_shrink([false, false])
        .show_rows(ui, row_height, ops.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for index in range {
                let op = &ops[index];
                render_op_row(ui, op, panel.checked.get_mut(index), row_height, theme);
            }
        });
}

fn render_op_row(ui: &mut egui::Ui, op: &PlannedOp, checked: Option<&mut bool>, row_height: f32, theme: &ThemeColors) {
    ui.horizontal(|ui| {
        let mut on = checked.as_deref().copied().unwrap_or(true);
        if ui
            .add_sized([22.0, row_height], egui::Checkbox::without_text(&mut on))
            .changed()
        {
            if let Some(slot) = checked {
                *slot = on;
            }
        }
        let risk_color = match op.risk {
            RiskLevel::Normal => theme.text_secondary,
            RiskLevel::Destructive => theme.danger,
            RiskLevel::RequiresForce => theme.warn,
        };
        ui.add_sized(
            [96.0, row_height],
            egui::Label::new(RichText::new(op.action.label()).color(risk_color).small()),
        );
        ui.add_sized(
            [360.0, row_height],
            egui::Label::new(RichText::new(op.rel.display().to_string()).color(theme.text_primary)),
        );
        let size = if op.source_size > 0 {
            format!("源 {}", ByteSize(op.source_size))
        } else if op.target_size > 0 {
            format!("目标 {}", ByteSize(op.target_size))
        } else {
            String::new()
        };
        ui.add_sized(
            [140.0, row_height],
            egui::Label::new(RichText::new(size).color(theme.text_dim).small()),
        );
        if op.risk != RiskLevel::Normal {
            ui.label(RichText::new(op.risk.label()).color(risk_color).small());
        }
        if let Some(note) = &op.note {
            ui.label(RichText::new(note).color(theme.text_dim).small());
        }
    });
}

fn render_actions(ui: &mut egui::Ui, panel: &mut SyncPanel, theme: &ThemeColors) {
    ui.horizontal(|ui| {
        let can_execute = !panel.executing
            && panel.checked.iter().any(|c| *c)
            && panel.plan.as_ref().is_some_and(|p| !p.ops.is_empty());
        if ui
            .add_enabled(can_execute, egui::Button::new("执行所选动作…"))
            .clicked()
        {
            panel.confirm_open = true;
        }
        if panel.executing {
            if ui.button("取消").clicked() {
                panel.cancel.store(true, Ordering::Relaxed);
            }
            ui.spinner();
            ui.label(RichText::new("后台执行中…").color(theme.text_secondary));
        }
        if ui.button("重新生成计划").clicked() {
            panel.reset_plan();
        }
        if let Some(report) = &panel.report {
            let label = if report.success() {
                RichText::new("上次执行成功").color(theme.success)
            } else {
                RichText::new(format!("上次执行有 {} 项失败", report.failed)).color(theme.danger)
            };
            ui.label(label);
        }
    });
}

fn render_progress(ui: &mut egui::Ui, panel: &mut SyncPanel, theme: &ThemeColors) {
    let total = panel.plan.as_ref().map(|p| p.ops.len()).unwrap_or(0);
    ui.label(
        RichText::new(format!("进度 {}/{}", panel.progress.len(), total))
            .color(theme.text_dim)
            .small(),
    );
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    egui::ScrollArea::vertical()
        .id_salt("sync-progress")
        .max_height(140.0)
        .auto_shrink([false, false])
        .show_rows(ui, row_height, panel.progress.len(), |ui, range| {
            for result in &panel.progress[range] {
                ui.horizontal(|ui| {
                    let (mark, color) = if result.ok {
                        ("✓", theme.success)
                    } else {
                        ("✗", theme.danger)
                    };
                    ui.label(RichText::new(mark).color(color));
                    ui.label(RichText::new(format!("{} {}", result.action, result.rel.display())).small());
                    if let Some(error) = &result.error {
                        ui.label(RichText::new(error).color(theme.danger).small());
                    }
                });
            }
        });
}

fn render_confirm(ctx: &egui::Context, panel: &mut SyncPanel, theme: &ThemeColors) {
    if !panel.confirm_open {
        return;
    }
    let Some(plan) = &panel.plan else {
        panel.confirm_open = false;
        return;
    };
    let selected = plan.select(&panel.checked);
    let summary = selected.summary;
    let mut open = true;
    let mut confirmed = false;
    let mut cancelled = false;

    egui::Window::new("确认执行同步")
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.label(RichText::new(format!("将执行 {} 条动作", selected.ops.len())).color(theme.text_primary));
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "建目录 {}、复制 {}（{}）、删文件 {}、删目录 {}、类型替换 {}",
                    summary.create_dirs,
                    summary.copy_files,
                    ByteSize(summary.copy_bytes),
                    summary.delete_files,
                    summary.delete_dirs,
                    summary.replace_types
                ))
                .color(theme.text_secondary),
            );
            if summary.deletes_require_force {
                ui.label(RichText::new("删除数量超过安全阈值，请确认已勾选「放行超阈值删除」").color(theme.danger));
            }
            if plan.mode == SyncMode::Mirror {
                ui.label(RichText::new("mirror 会删除目标端多余文件，删除方式不可恢复时请再次确认").color(theme.warn));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("确认执行").color(theme.danger)).clicked() {
                    confirmed = true;
                }
                if ui.button("取消").clicked() {
                    cancelled = true;
                }
            });
        });

    if confirmed {
        panel.confirm_open = false;
        start_execution(ctx, panel, selected);
    } else if cancelled || !open {
        panel.confirm_open = false;
    }
}

fn start_execution(ctx: &egui::Context, panel: &mut SyncPanel, plan: SyncPlan) {
    panel.executing = true;
    panel.report = None;
    panel.progress.clear();
    panel.cancel = Arc::new(AtomicBool::new(false));
    let cancel = panel.cancel.clone();
    let options = ExecuteOptions {
        on_error: panel.on_error,
        verify: panel.verify,
    };
    let delete_mode = panel.delete_mode;
    let (tx, rx) = channel::<ExecMessage>();
    panel.rx = Some(rx);

    let repaint = ctx.clone();
    std::thread::spawn(move || {
        let sink = FsSyncSink::new(&plan.source, &plan.target, delete_mode);
        // 目标根目录可能尚不存在，先创建；失败也交给后续动作报错
        let _ = SyncSink::ensure_dir(&sink, Path::new(""));
        let service = SyncService::new(DirDiffService::new(Arc::new(FsEntrySource), Arc::new(Blake3Hasher)));
        let sender: Sender<ExecMessage> = tx;
        let mut on_op = |result: &OpResult| {
            let _ = sender.send(ExecMessage::Op(result.clone()));
            repaint.request_repaint();
        };
        let report = service.execute(&plan, &sink, options, &cancel, Some(&mut on_op));
        let _ = sender.send(ExecMessage::Done(report));
        repaint.request_repaint();
    });
}

fn poll_execution(panel: &mut SyncPanel, ctx: &egui::Context) {
    let Some(rx) = panel.rx.as_ref() else { return };
    let mut done = false;
    while let Ok(message) = rx.try_recv() {
        match message {
            ExecMessage::Op(result) => panel.progress.push(result),
            ExecMessage::Done(report) => {
                panel.executing = false;
                panel.report = Some(report);
                done = true;
            },
        }
    }
    if done {
        panel.rx = None;
    } else if panel.executing {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::application::dir_diff_service::{default_walk_options, DirDiffRequest};
    use crate::domain::diff::CompareOptions;

    fn base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("treesize-guipanel-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    fn real_diff(src: &Path, dst: &Path) -> DirDiffResult {
        let service = DirDiffService::new(Arc::new(FsEntrySource), Arc::new(Blake3Hasher));
        service
            .compare(&DirDiffRequest {
                left_root: src.to_path_buf(),
                right_root: dst.to_path_buf(),
                walk: default_walk_options(),
                options: CompareOptions::default(),
            })
            .unwrap()
    }

    #[test]
    fn panel_builds_renders_and_executes() {
        let dir = base("full");
        let src = dir.join("src");
        let dst = dir.join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"hello").unwrap();
        fs::write(src.join("sub").join("b.txt"), b"world").unwrap();
        fs::write(dst.join("gone.txt"), b"stale").unwrap();

        let result = real_diff(&src, &dst);
        let ctx = egui::Context::default();
        let theme = crate::gui::theme::apply_theme(&ctx, true);

        let mut panel = SyncPanel {
            open: true,
            mode: SyncMode::Mirror,
            ..Default::default()
        };

        // 第一帧：选项区 + 「生成同步计划」按钮（未生成计划）
        let _ = ctx.run(Default::default(), |ctx| {
            render_sync_window(ctx, &mut panel, Some(&result), &src, &dst, &theme);
        });
        assert!(panel.plan.is_none());
        assert!(panel.plan_error.is_none());

        // 走 GUI 的生成计划分支
        build(&mut panel, &result, &src, &dst);
        let plan = panel.plan.as_ref().expect("应生成计划");
        assert!(!plan.ops.is_empty());
        assert_eq!(panel.checked.len(), plan.ops.len());
        assert!(panel.checked.iter().all(|c| *c));

        // 第二帧：计划表格
        let _ = ctx.run(Default::default(), |ctx| {
            render_sync_window(ctx, &mut panel, Some(&result), &src, &dst, &theme);
        });

        // 第三帧：二次确认弹窗（不点按钮，只验证布局不 panic）
        panel.confirm_open = true;
        let _ = ctx.run(Default::default(), |ctx| {
            render_sync_window(ctx, &mut panel, Some(&result), &src, &dst, &theme);
        });
        panel.confirm_open = false;

        // 走 GUI 的执行分支：真实后台线程 + 进度轮询
        let selected = panel.plan.as_ref().unwrap().select(&panel.checked);
        panel.delete_mode = DeleteMode::Permanent;
        start_execution(&ctx, &mut panel, selected);
        for _ in 0..200 {
            poll_execution(&mut panel, &ctx);
            if panel.report.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let report = panel.report.as_ref().expect("执行应完成");
        assert!(report.success(), "执行失败：{:?}", report.results);
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(dst.join("sub").join("b.txt")).unwrap(), b"world");
        assert!(!dst.join("gone.txt").exists(), "mirror 应删除多余文件");
        assert!(!panel.executing);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn guard_error_shows_in_panel() {
        let dir = base("guard");
        let src = dir.join("empty");
        let dst = dir.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("keep.txt"), b"keep").unwrap();
        let result = real_diff(&src, &dst);

        let mut panel = SyncPanel {
            mode: SyncMode::Mirror,
            ..Default::default()
        };
        build(&mut panel, &result, &src, &dst);
        assert!(panel.plan.is_none());
        assert!(panel.plan_error.as_deref().unwrap_or_default().contains("源目录为空"));

        let ctx = egui::Context::default();
        let theme = crate::gui::theme::apply_theme(&ctx, false);
        let _ = ctx.run(Default::default(), |ctx| {
            render_sync_window(ctx, &mut panel, Some(&result), &src, &dst, &theme);
        });
        fs::remove_dir_all(&dir).unwrap();
    }
}
