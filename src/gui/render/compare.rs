//! 「对比」Tab：文件内容并排对比与文件夹差异列表
//!
//! P1 阶段只读：不提供编辑，也不写盘。文件对比与目录对比都在后台线程执行，
//! UI 线程只轮询结果，避免 10 万文件目录对比把界面卡死。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{self, Color32, RichText, Sense, Stroke, TextStyle};

use crate::application::{
    default_walk_options, BinarySummary, ContentDiffOutcome, ContentDiffRequest, ContentDiffService, DirDiffRequest,
    DirDiffService,
};
use crate::domain::diff::{
    CompareMode, CompareOptions, DiffAlgorithm, DiffOptions, DirDiffResult, DirEntryDiff, EntryKind, EntryState,
    RowTag, Span, TextDiffModel,
};
use crate::domain::value_objects::ByteSize;
use crate::gui::render::sync_panel::SyncPanel;
use crate::gui::theme::ThemeColors;
use crate::infrastructure::{Blake3Hasher, FsEntrySource, FsTextSource, SimilarEngine};

/// 对比目标
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareTarget {
    Files,
    Dirs,
}

impl CompareTarget {
    fn label(self) -> &'static str {
        match self {
            Self::Files => "文件内容",
            Self::Dirs => "文件夹",
        }
    }
}

/// 单次对比结果
pub enum CompareOutcome {
    Text(Box<TextDiffModel>),
    Binary(BinarySummary),
    Dir(Box<DirDiffResult>),
}

type CompareMessage = std::result::Result<CompareOutcome, String>;

/// 文本差异导航状态
#[derive(Default, Clone, Copy)]
pub struct TextNav {
    /// 当前差异段下标（0 起）
    current: usize,
    /// 待滚动到的差异段
    pending: Option<usize>,
}

/// 独立差异窗口（从目录列表点开某个文件对）
pub struct DiffView {
    pub title: String,
    pub outcome: CompareOutcome,
    pub nav: TextNav,
}

/// 对比页状态
pub struct ComparePane {
    pub target: CompareTarget,
    pub left: String,
    pub right: String,
    pub compare_mode: CompareMode,
    pub only_different: bool,
    pub ignore_whitespace: bool,
    pub ignore_case: bool,
    pub ignore_eol: bool,
    pub algorithm: DiffAlgorithm,
    running: bool,
    rx: Option<Receiver<CompareMessage>>,
    pub outcome: Option<CompareOutcome>,
    pub error: Option<String>,
    pub detail: Option<DiffView>,
    nav: TextNav,
    /// 同步面板（生成计划、勾选、执行）
    pub sync: SyncPanel,
}

impl ComparePane {
    pub fn new(initial: &Path) -> Self {
        Self {
            target: CompareTarget::Dirs,
            left: initial.display().to_string(),
            right: String::new(),
            compare_mode: CompareMode::Mtime,
            only_different: true,
            ignore_whitespace: false,
            ignore_case: false,
            ignore_eol: false,
            algorithm: DiffAlgorithm::Myers,
            running: false,
            rx: None,
            outcome: None,
            error: None,
            detail: None,
            nav: TextNav::default(),
            sync: SyncPanel::default(),
        }
    }

    fn reset_result(&mut self) {
        self.outcome = None;
        self.error = None;
        self.detail = None;
        self.nav = TextNav::default();
    }
}

/// 渲染整个对比页
pub fn render_compare(ui: &mut egui::Ui, ctx: &egui::Context, pane: &mut ComparePane, theme: &ThemeColors) {
    poll_result(pane, ctx);

    render_toolbar(ui, ctx, pane, theme);
    ui.separator();

    if pane.running {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("正在对比…").color(theme.text_secondary));
        });
        return;
    }

    if let Some(error) = &pane.error {
        ui.add_space(6.0);
        ui.label(RichText::new(format!("对比失败：{error}")).color(theme.danger));
        return;
    }

    let mut open_rel: Option<PathBuf> = None;
    match &pane.outcome {
        None => {
            ui.add_space(20.0);
            ui.label(
                RichText::new("选择两侧路径后点击「开始对比」。P1 只读：不会修改任何文件。").color(theme.text_dim),
            );
        },
        Some(CompareOutcome::Text(model)) => {
            render_text_diff(ui, model, theme, &mut pane.nav);
        },
        Some(CompareOutcome::Binary(summary)) => render_binary(ui, summary, theme),
        Some(CompareOutcome::Dir(result)) => {
            render_dir_result(ui, result, theme, pane.only_different, &mut open_rel);
        },
    }

    if let Some(rel) = open_rel {
        open_file_diff(pane, &rel, ctx);
    }

    render_detail_window(ctx, pane, theme);

    let dir_result = match pane.outcome.as_ref() {
        Some(CompareOutcome::Dir(result)) => Some(result.as_ref()),
        _ => None,
    };
    let source = PathBuf::from(pane.left.trim());
    let target = PathBuf::from(pane.right.trim());
    crate::gui::render::sync_panel::render_sync_window(ctx, &mut pane.sync, dir_result, &source, &target, theme);
}

fn poll_result(pane: &mut ComparePane, ctx: &egui::Context) {
    let message = pane.rx.as_ref().and_then(|rx| rx.try_recv().ok());
    if let Some(message) = message {
        pane.rx = None;
        pane.running = false;
        match message {
            Ok(outcome) => {
                pane.outcome = Some(outcome);
                pane.nav = TextNav::default();
            },
            Err(error) => pane.error = Some(error),
        }
    }
    if pane.running {
        // 后台线程完成时会 request_repaint，这里只做低频兜底轮询
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
}

/// 「浏览…」按钮预留宽度（CJK 文案按 24px 高度下的最大字宽估算）
const BROWSE_W: f32 = 72.0;
/// 「⇄」交换按钮预留宽度
const SWAP_W: f32 = 38.0;

/// 路径输入框宽度：先扣掉两个「浏览…」、交换按钮和 4 段间距，再把剩余宽度对半分。
///
/// 之前只扣了 150px，导致右侧「浏览…」和工具栏按钮被挤出窗口。
fn path_field_width(available: f32, spacing: f32) -> f32 {
    let reserved = BROWSE_W * 2.0 + SWAP_W + spacing * 4.0;
    ((available - reserved) / 2.0).max(140.0)
}

fn render_toolbar(ui: &mut egui::Ui, ctx: &egui::Context, pane: &mut ComparePane, theme: &ThemeColors) {
    let can_run = !pane.running
        && !pane.left.trim().is_empty()
        && !pane.right.trim().is_empty()
        && pane.left.trim() != pane.right.trim();
    let has_dir =
        pane.target == CompareTarget::Dirs && matches!(pane.outcome, Some(CompareOutcome::Dir(_))) && !pane.running;

    let mut start_clicked = false;
    let mut sync_clicked = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("对比目标").color(theme.text_secondary));
        let mut target = pane.target;
        for candidate in [CompareTarget::Files, CompareTarget::Dirs] {
            ui.selectable_value(&mut target, candidate, candidate.label());
        }
        if target != pane.target {
            pane.target = target;
            pane.reset_result();
        }

        // 动作按钮放在这一行：这一行内容短，右侧留白足够，不会被算法选项挤出去
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(can_run, egui::Button::new(RichText::new("开始对比")))
                .clicked()
            {
                start_clicked = true;
            }
            if ui
                .add_enabled(has_dir, egui::Button::new("同步…"))
                .on_hover_text("把左侧更新/镜像到右侧（先看计划，再确认执行）")
                .clicked()
            {
                sync_clicked = true;
            }
        });
    });
    if start_clicked {
        start_compare(pane, ctx);
    }
    if sync_clicked {
        pane.sync.open = true;
    }

    ui.add_space(4.0);

    let spacing = ui.spacing().item_spacing.x;
    let field_w = path_field_width(ui.available_width(), spacing);
    ui.horizontal(|ui| {
        ui.add_sized(
            [field_w, 24.0],
            egui::TextEdit::singleline(&mut pane.left).hint_text("左侧路径"),
        );
        if ui.add_sized([BROWSE_W, 24.0], egui::Button::new("浏览…")).clicked() {
            if let Some(path) = pick_path(pane.target) {
                pane.left = path.display().to_string();
            }
        }
        if ui
            .add_sized([SWAP_W, 24.0], egui::Button::new("⇄"))
            .on_hover_text("交换左右")
            .clicked()
        {
            std::mem::swap(&mut pane.left, &mut pane.right);
        }
        ui.add_sized(
            [field_w, 24.0],
            egui::TextEdit::singleline(&mut pane.right).hint_text("右侧路径"),
        );
        if ui.add_sized([BROWSE_W, 24.0], egui::Button::new("浏览…")).clicked() {
            if let Some(path) = pick_path(pane.target) {
                pane.right = path.display().to_string();
            }
        }
    });

    ui.add_space(4.0);

    ui.horizontal_wrapped(|ui| match pane.target {
        CompareTarget::Files => {
            ui.label(RichText::new("算法").color(theme.text_secondary));
            let mut algorithm = pane.algorithm;
            for candidate in [DiffAlgorithm::Myers, DiffAlgorithm::Patience, DiffAlgorithm::Lcs] {
                ui.selectable_value(&mut algorithm, candidate, candidate.label());
            }
            pane.algorithm = algorithm;

            ui.add_space(8.0);
            ui.checkbox(&mut pane.ignore_whitespace, "忽略空白");
            ui.checkbox(&mut pane.ignore_case, "忽略大小写");
            ui.checkbox(&mut pane.ignore_eol, "忽略行尾");
        },
        CompareTarget::Dirs => {
            ui.label(RichText::new("口径").color(theme.text_secondary));
            let mut mode = pane.compare_mode;
            for (candidate, label) in [
                (CompareMode::Size, "仅大小"),
                (CompareMode::Mtime, "大小+时间"),
                (CompareMode::Hash, "大小+时间+哈希"),
            ] {
                ui.selectable_value(&mut mode, candidate, label);
            }
            pane.compare_mode = mode;

            ui.add_space(8.0);
            ui.checkbox(&mut pane.only_different, "只看差异");
        },
    });
}

fn pick_path(target: CompareTarget) -> Option<PathBuf> {
    match target {
        CompareTarget::Files => rfd::FileDialog::new().pick_file(),
        CompareTarget::Dirs => rfd::FileDialog::new().pick_folder(),
    }
}

fn start_compare(pane: &mut ComparePane, ctx: &egui::Context) {
    pane.reset_result();
    pane.running = true;

    let (tx, rx) = channel::<CompareMessage>();
    pane.rx = Some(rx);

    let target = pane.target;
    let left = PathBuf::from(pane.left.trim());
    let right = PathBuf::from(pane.right.trim());
    let file_request = ContentDiffRequest {
        left: left.clone(),
        right: right.clone(),
        options: DiffOptions {
            ignore_whitespace: pane.ignore_whitespace,
            ignore_case: pane.ignore_case,
        },
        algorithm: pane.algorithm,
    };
    let dir_request = DirDiffRequest {
        left_root: left,
        right_root: right,
        walk: default_walk_options(),
        options: CompareOptions {
            mode: pane.compare_mode,
            mtime_tolerance_ms: 2_000,
            case_insensitive: cfg!(windows),
        },
    };

    let repaint_ctx = ctx.clone();
    std::thread::spawn(move || {
        let message = match target {
            CompareTarget::Files => compare_files(&file_request),
            CompareTarget::Dirs => compare_dirs(&dir_request),
        };
        let _ = tx.send(message);
        repaint_ctx.request_repaint();
    });
}

fn compare_files(request: &ContentDiffRequest) -> CompareMessage {
    let service = ContentDiffService::new(
        Arc::new(FsTextSource::default()),
        Arc::new(SimilarEngine),
        Arc::new(Blake3Hasher),
    );
    service
        .compare(request)
        .map(|outcome| match outcome {
            ContentDiffOutcome::Text(model) => CompareOutcome::Text(model),
            ContentDiffOutcome::Binary(summary) => CompareOutcome::Binary(summary),
        })
        .map_err(|e| e.to_string())
}

fn compare_dirs(request: &DirDiffRequest) -> CompareMessage {
    let service = DirDiffService::new(Arc::new(FsEntrySource), Arc::new(Blake3Hasher));
    service
        .compare(request)
        .map(|result| CompareOutcome::Dir(Box::new(result)))
        .map_err(|e| e.to_string())
}

fn open_file_diff(pane: &mut ComparePane, rel: &Path, ctx: &egui::Context) {
    let left = PathBuf::from(pane.left.trim()).join(rel);
    let right = PathBuf::from(pane.right.trim()).join(rel);
    let request = ContentDiffRequest {
        left,
        right,
        options: DiffOptions {
            ignore_whitespace: pane.ignore_whitespace,
            ignore_case: pane.ignore_case,
        },
        algorithm: pane.algorithm,
    };
    match compare_files(&request) {
        Ok(outcome) => {
            pane.detail = Some(DiffView {
                title: rel.display().to_string(),
                outcome,
                nav: TextNav::default(),
            });
        },
        Err(error) => pane.error = Some(error),
    }
    ctx.request_repaint();
}

// ─────────────────────────── 文本差异 ───────────────────────────

fn render_text_diff(ui: &mut egui::Ui, model: &TextDiffModel, theme: &ThemeColors, nav: &mut TextNav) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("相同 {}", model.stats.equal)).color(theme.text_secondary));
        ui.label(RichText::new(format!("删除 {}", model.stats.delete)).color(theme.danger));
        ui.label(RichText::new(format!("新增 {}", model.stats.insert)).color(theme.success));
        ui.label(RichText::new(format!("修改 {}", model.stats.replace)).color(theme.warn));
        ui.add_space(12.0);
        ui.label(
            RichText::new(format!(
                "{} / {} ↔ {} / {}",
                model.left_meta.encoding,
                model.left_meta.line_ending.label(),
                model.right_meta.encoding,
                model.right_meta.line_ending.label()
            ))
            .color(theme.text_dim)
            .small(),
        );
    });

    if model.flags.any() {
        ui.horizontal_wrapped(|ui| {
            if model.flags.only_eol_differs {
                ui.label(RichText::new("两侧仅行尾不同").color(theme.warn).small());
            }
            if model.flags.only_whitespace_differs {
                ui.label(RichText::new("两侧仅空白不同").color(theme.warn).small());
            }
            if model.flags.only_case_differs {
                ui.label(RichText::new("两侧仅大小写不同").color(theme.warn).small());
            }
        });
    }

    let hunk_count = model.hunks.len();
    ui.horizontal(|ui| {
        let prev_clicked = ui.button("▲ 上一个差异").clicked();
        let next_clicked = ui.button("▼ 下一个差异").clicked();
        let (f8_next, f8_prev) = ui.input(|i| {
            let pressed = i.key_pressed(egui::Key::F8);
            (pressed && !i.modifiers.shift, pressed && i.modifiers.shift)
        });
        if hunk_count > 0 {
            ui.label(
                RichText::new(format!("差异 {}/{}", nav.current.min(hunk_count - 1) + 1, hunk_count))
                    .color(theme.text_secondary),
            );
        } else {
            ui.label(RichText::new("无差异").color(theme.success));
        }

        if hunk_count > 0 && (prev_clicked || f8_prev) {
            nav.current = nav.current.saturating_sub(1);
            nav.pending = Some(nav.current);
        }
        if hunk_count > 0 && (next_clicked || f8_next) {
            nav.current = (nav.current + 1).min(hunk_count - 1);
            nav.pending = Some(nav.current);
        }
    });

    let font = ui
        .style()
        .text_styles
        .get(&TextStyle::Monospace)
        .cloned()
        .unwrap_or_else(|| egui::FontId::monospace(13.0));
    let row_height = font.size + 6.0;

    let scroll_offset = nav
        .pending
        .take()
        .and_then(|index| model.hunks.get(index))
        .map(|h| h.start as f32 * row_height);

    let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
    if let Some(offset) = scroll_offset {
        area = area.vertical_scroll_offset(offset);
    }

    let total = model.rows.len();
    area.show_rows(ui, row_height, total, |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let width = ui.available_width();
        let text_width = ((width - 44.0 * 2.0 - 34.0) * 0.5).max(80.0);
        for index in range {
            let row = &model.rows[index];
            let fill = match row.tag {
                RowTag::Delete => theme.diff_delete_bg,
                RowTag::Insert => theme.diff_insert_bg,
                RowTag::Replace => theme.diff_replace_bg,
                RowTag::Equal => Color32::TRANSPARENT,
            };
            egui::Frame::none()
                .fill(fill)
                .inner_margin(egui::Margin::symmetric(2.0, 0.0))
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [40.0, row_height],
                            egui::Label::new(
                                RichText::new(row.left_no.map(|n| n.to_string()).unwrap_or_default())
                                    .monospace()
                                    .color(theme.text_dim),
                            ),
                        );
                        ui.add_sized(
                            [text_width, row_height],
                            egui::Label::new(layout_spans(
                                &row.left,
                                theme.text_primary,
                                theme.danger,
                                theme.bg_hover,
                                &font,
                            ))
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                        ui.add_sized(
                            [8.0, row_height],
                            egui::Label::new(RichText::new("│").color(theme.border)),
                        );
                        ui.add_sized(
                            [text_width, row_height],
                            egui::Label::new(layout_spans(
                                &row.right,
                                theme.text_primary,
                                theme.success,
                                theme.bg_hover,
                                &font,
                            ))
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                        ui.add_sized(
                            [40.0, row_height],
                            egui::Label::new(
                                RichText::new(row.right_no.map(|n| n.to_string()).unwrap_or_default())
                                    .monospace()
                                    .color(theme.text_dim),
                            ),
                        );
                    });
                });
        }
    });
}

fn layout_spans(
    spans: &[Span],
    color: Color32,
    emphasis_color: Color32,
    emphasis_bg: Color32,
    font: &egui::FontId,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    for span in spans {
        let mut format = TextFormat {
            font_id: font.clone(),
            color,
            ..Default::default()
        };
        if span.emphasis {
            format.color = emphasis_color;
            format.background = emphasis_bg;
            format.underline = Stroke::new(1.2_f32, emphasis_color);
        }
        job.append(&span.text, 0.0, format);
    }
    job
}

fn render_binary(ui: &mut egui::Ui, summary: &BinarySummary, theme: &ThemeColors) {
    ui.add_space(10.0);
    egui::Frame::none()
        .fill(theme.bg_card)
        .inner_margin(egui::Margin::symmetric(12.0, 10.0))
        .show(ui, |ui| {
            ui.label(RichText::new("无法逐行对比").color(theme.warn).strong());
            ui.label(RichText::new(&summary.reason).color(theme.text_secondary));
            ui.label(
                RichText::new(format!(
                    "左 {} ↔ 右 {}　结论：{}",
                    ByteSize(summary.left_bytes),
                    ByteSize(summary.right_bytes),
                    if summary.identical {
                        "内容一致"
                    } else {
                        "内容不同"
                    }
                ))
                .color(if summary.identical { theme.success } else { theme.danger }),
            );
        });
}

// ─────────────────────────── 目录差异 ───────────────────────────

fn render_dir_result(
    ui: &mut egui::Ui,
    result: &DirDiffResult,
    theme: &ThemeColors,
    only_different: bool,
    open_rel: &mut Option<PathBuf>,
) {
    let summary = &result.summary;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("条目 {}", result.entries.len())).color(theme.text_secondary));
        ui.label(RichText::new(format!("内容不同 {}", summary.content_diff)).color(theme.danger));
        ui.label(RichText::new(format!("元数据不同 {}", summary.meta_diff)).color(theme.warn));
        ui.label(RichText::new(format!("仅左 {}", summary.left_only)).color(theme.accent));
        ui.label(RichText::new(format!("仅右 {}", summary.right_only)).color(theme.success));
        ui.label(RichText::new(format!("冲突 {}", summary.conflict)).color(theme.warn));
        ui.label(RichText::new(format!("不可读 {}", summary.unreadable)).color(theme.text_dim));
        ui.add_space(12.0);
        ui.label(
            RichText::new(format!(
                "总量 {} ↔ {}（口径 {}）",
                ByteSize(summary.total_left_bytes),
                ByteSize(summary.total_right_bytes),
                result.mode
            ))
            .color(theme.text_dim)
            .small(),
        );
    });
    ui.label(
        RichText::new("点击有差异的文件行可打开并排视图（只读）")
            .color(theme.text_dim)
            .small(),
    );
    ui.add_space(4.0);

    let rows: Vec<&DirEntryDiff> = result
        .entries
        .iter()
        .filter(|entry| !only_different || entry.state.is_difference())
        .collect();

    if rows.is_empty() {
        ui.add_space(12.0);
        ui.label(RichText::new("两侧没有差异").color(theme.success));
        return;
    }

    let row_height = ui.text_style_height(&TextStyle::Body) + 6.0;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show_rows(ui, row_height, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for entry in &rows[range] {
                let width = ui.available_width();
                ui.horizontal(|ui| {
                    let (label_color, _) = state_style(entry.state, theme);
                    ui.add_sized(
                        [76.0, row_height],
                        egui::Label::new(RichText::new(entry.state.label()).color(label_color).small()),
                    );

                    let path_width = (width - 76.0 - 150.0 - 200.0).max(120.0);
                    let rel_text = if entry.is_dir() {
                        format!("{}/", entry.rel.display())
                    } else {
                        entry.rel.display().to_string()
                    };
                    let clickable = entry.left.is_some() && entry.right.is_some() && !entry.is_dir();
                    let response = ui.add_sized(
                        [path_width, row_height],
                        egui::Label::new(RichText::new(rel_text).color(theme.text_primary)).sense(if clickable {
                            Sense::click()
                        } else {
                            Sense::hover()
                        }),
                    );
                    if clickable {
                        if response.clicked() {
                            *open_rel = Some(entry.rel.clone());
                        }
                        if response.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                    }

                    ui.add_sized([80.0, row_height], egui::Label::new(side_size(entry, true, theme)));
                    ui.add_sized([80.0, row_height], egui::Label::new(side_size(entry, false, theme)));

                    if entry.is_dir() && entry.has_diff_below {
                        ui.label(
                            RichText::new(format!("子差异 {}", entry.diff_count_below))
                                .color(theme.text_dim)
                                .small(),
                        );
                    }
                    if let Some(note) = &entry.note {
                        ui.label(RichText::new(note).color(theme.text_dim).small());
                    }
                });
            }
        });
}

fn state_style(state: EntryState, theme: &ThemeColors) -> (Color32, Color32) {
    match state {
        EntryState::Same => (theme.success, theme.bg_surface),
        EntryState::ContentDifferent => (theme.danger, theme.diff_delete_bg),
        EntryState::MetaDifferent => (theme.warn, theme.diff_replace_bg),
        EntryState::LeftOnly => (theme.accent, theme.bg_surface),
        EntryState::RightOnly => (theme.success, theme.bg_surface),
        EntryState::TypeConflict => (theme.warn, theme.diff_replace_bg),
        EntryState::Unreadable => (theme.text_dim, theme.bg_surface),
        EntryState::Skipped => (theme.text_dim, theme.bg_surface),
    }
}

fn side_size(entry: &DirEntryDiff, left: bool, theme: &ThemeColors) -> RichText {
    let meta = if left {
        entry.left.as_ref()
    } else {
        entry.right.as_ref()
    };
    match meta {
        Some(meta) if meta.kind == EntryKind::Dir => RichText::new("目录").color(theme.text_dim).small(),
        Some(meta) => RichText::new(ByteSize(meta.size).to_string())
            .color(theme.text_secondary)
            .small(),
        None => RichText::new("—").color(theme.text_dim).small(),
    }
}

// ─────────────────────────── 差异窗口 ───────────────────────────

fn render_detail_window(ctx: &egui::Context, pane: &mut ComparePane, theme: &ThemeColors) {
    let Some(view) = &mut pane.detail else { return };
    let mut open = true;
    egui::Window::new(format!("并排差异 — {}", view.title))
        .open(&mut open)
        .resizable(true)
        .default_size([1000.0, 620.0])
        .show(ctx, |ui| match &view.outcome {
            CompareOutcome::Text(model) => render_text_diff(ui, model, theme, &mut view.nav),
            CompareOutcome::Binary(summary) => render_binary(ui, summary, theme),
            CompareOutcome::Dir(_) => {
                ui.label(RichText::new("该结果不是文件差异").color(theme.text_dim));
            },
        });
    if !open {
        pane.detail = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_fields_and_buttons_fit_the_row() {
        let spacing = 8.0;
        // 常规窗口：两个路径框 + 两个浏览按钮 + 交换按钮 + 间距，正好占满一行
        for width in [1920.0_f32, 1280.0] {
            let field = path_field_width(width, spacing);
            let used = field * 2.0 + BROWSE_W * 2.0 + SWAP_W + spacing * 4.0;
            assert!((used - width).abs() < 0.01, "{width} 宽下实际占用 {used}");
        }
        // 极窄窗口：路径框退到最小宽度 140，按钮仍然完整可见
        assert_eq!(path_field_width(460.0, spacing), 140.0);
        // 宽窗口把余量分给路径框
        assert!(path_field_width(1600.0, spacing) > 600.0);
    }

    #[test]
    fn toolbar_renders_headless() {
        let ctx = egui::Context::default();
        let theme = crate::gui::theme::apply_theme(&ctx, true);
        let mut pane = ComparePane::new(Path::new("D:/data"));
        pane.right = "E:/backup".into();
        for _ in 0..2 {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_compare(ui, ctx, &mut pane, &theme);
                });
            });
        }
    }
}
