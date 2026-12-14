//! GUI 外壳渲染：工具栏、设置窗口、删除确认、状态栏、Tab 栏（从 app.rs 拆出，纯搬移）

use std::sync::Arc;

use egui::Vec2;

use super::super::widgets::{painter_dot, render_tab_button};
use super::tabs::{Tab, TAB_GROUP_LABELS};
use super::{Snapshot, TreeSizeApp};

impl TreeSizeApp {
    pub(super) fn tab_badge(&self, tab: Tab) -> Option<u64> {
        let s = self.state.lock().unwrap();
        s.node.as_ref()?;
        match tab {
            Tab::Tree | Tab::Treemap | Tab::Dashboard | Tab::Trend => None,
            Tab::TopFiles => Some(self.top_n as u64),
            Tab::Classify => self.cached_classify.as_ref().and_then(|r| {
                let n = r.by_category.len() as u64;
                // 0 时不显示徽标，避免视觉噪音（审查报告 U2）
                (n > 0).then_some(n)
            }),
            Tab::Duplicates => self
                .cached_duplicates
                .as_ref()
                .and_then(|r| (!r.groups.is_empty()).then_some(r.groups.len() as u64)),
            Tab::Waste => self
                .cached_waste
                .as_ref()
                .and_then(|r| (!r.items.is_empty()).then_some(r.items.len() as u64)),
            Tab::Collect => {
                let n = self.drag_collector.items.len() as u64;
                (n > 0).then_some(n)
            },
            Tab::Compare => None,
        }
    }

    pub(super) fn render_toolbar(&mut self, ctx: &egui::Context) {
        let running = self.state.try_lock().map(|s| s.running).unwrap_or(false);

        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            egui::Frame::none()
                .fill(self.theme.bg_surface)
                .inner_margin(egui::Margin::symmetric(6.0, 4.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("扫描路径：").color(self.theme.text_secondary));

                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.path_input)
                                .desired_width(250.0)
                                .hint_text("输入目录路径…"),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            self.start_scan();
                        }

                        if !self.path_history.is_empty() {
                            ui.menu_button("历史", |ui| {
                                for p in self.path_history.iter().rev() {
                                    if ui.button(p).clicked() {
                                        self.path_input = p.clone();
                                        ui.close_menu();
                                    }
                                }
                            });
                        }

                        if ui.button("选择").clicked() {
                            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                                self.path_input = path.display().to_string();
                            }
                        }

                        let scan_label = if running { "扫描中" } else { "▶ 扫描" };
                        let scan_btn =
                            egui::Button::new(
                                egui::RichText::new(scan_label).color(self.theme.on_accent).strong(),
                            )
                                .fill(if running {
                                    self.theme.text_dim
                                } else {
                                    self.theme.accent
                                })
                                .min_size(Vec2::new(60.0, 24.0));
                        if ui.add_enabled(!running, scan_btn).clicked() {
                            self.start_scan();
                        }

                        if running {
                            let cancel_btn = egui::Button::new(egui::RichText::new("取消").color(self.theme.danger))
                                .fill(self.theme.bg_card);
                            if ui.add(cancel_btn).clicked() {
                                self.cancel_scan();
                            }
                        }

                        ui.separator();
                        ui.checkbox(&mut self.show_hidden, "显示隐藏");
                        ui.separator();
                        ui.label(egui::RichText::new("TopN:").color(self.theme.text_secondary));
                        ui.add(egui::DragValue::new(&mut self.top_n).range(1..=500));
                        ui.separator();

                        if ui.button("设置").clicked() {
                            self.show_settings = !self.show_settings;
                        }
                        // ── 右侧：Tree 标签下的搜索 inline ──
                        if self.selected_tab == Tab::Tree {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("清除").clicked() {
                                    self.search_text.clear();
                                }
                                ui.checkbox(&mut self.search_match_full, "完全匹配");
                                ui.checkbox(&mut self.search_case_sensitive, "区分大小写");
                                ui.label(egui::RichText::new("查找：").color(self.theme.text_secondary));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.search_text)
                                        .desired_width(120.0)
                                        .hint_text("查找文件…"),
                                );
                            });
                        }
                    });
                });
        });
    }

    /// 设置面板（审查报告 U7）：由悬浮 Window 改为右侧固定 SidePanel，
    /// 不再覆盖 Tab 栏，可拖宽，无折叠态困惑。
    pub(super) fn render_settings_panel(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        egui::SidePanel::right("settings_panel")
            .resizable(true)
            .width_range(280.0..=480.0)
            .default_width(340.0)
            .show(ctx, |ui| {
                ui.heading("设置");
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("字体缩放").color(self.theme.text_primary));
                    if ui.small_button("重置").clicked() {
                        self.font_scale = 1.0;
                    }
                });
                ui.add(
                    egui::Slider::new(&mut self.font_scale, 0.8..=2.0)
                        .text("倍")
                        .step_by(0.05),
                );
                ui.separator();
                let theme_options = [("浅色", false, false), ("深色", true, false), ("跟随系统", true, true)];
                // 确定当前选中的索引
                let selected_idx = if self.theme_follow_system {
                    2
                } else if self.dark_mode {
                    1
                } else {
                    0
                };
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("主题：").color(self.theme.text_primary));
                    for (i, (label, is_dark, follow)) in theme_options.iter().enumerate() {
                        let is_sel = i == selected_idx;
                        let btn = egui::Button::new(egui::RichText::new(*label).color(if is_sel {
                            self.theme.tab_text_active
                        } else {
                            self.theme.text_secondary
                        }))
                        .fill(if is_sel {
                            self.theme.tab_active_bg
                        } else {
                            self.theme.tab_inactive_bg
                        })
                        .rounding(egui::Rounding::same(4.0));
                        if ui.add(btn).clicked() {
                            self.theme_follow_system = *follow;
                            if !follow {
                                self.dark_mode = *is_dark;
                            } else {
                                #[cfg(target_os = "windows")]
                                {
                                    self.dark_mode = detect_system_dark_mode();
                                }
                                #[cfg(not(target_os = "windows"))]
                                {
                                    self.dark_mode = true;
                                }
                            }
                            self.theme_dirty = true;
                        }
                    }
                });
                ui.separator();
                // 审查报告 U9：字体信息由状态栏移入设置面板，并附带当前实际字号
                let font_px = (16.0 * self.font_scale) as u32;
                #[cfg(embedded_font)]
                ui.label(
                    egui::RichText::new(format!("字体：Noto Sans SC (内嵌) · {}px", font_px))
                        .color(self.theme.text_secondary),
                );
                #[cfg(not(embedded_font))]
                ui.label(
                    egui::RichText::new(format!("字体：系统字体 · {}px", font_px))
                        .color(self.theme.text_secondary),
                );
                ui.separator();
                ui.label(egui::RichText::new("扫描引擎：").color(self.theme.text_primary));
                let engine = &mut self.options.engine;
                ui.horizontal(|ui| {
                    if ui
                        .radio_value(engine, crate::domain::ScanEngineType::Auto, "自动")
                        .clicked()
                    {
                        tracing::info!("扫描引擎切换为：自动");
                    }
                    if ui
                        .radio_value(engine, crate::domain::ScanEngineType::Fs, "文件系统")
                        .clicked()
                    {
                        tracing::info!("扫描引擎切换为：文件系统");
                    }
                    #[cfg(target_os = "windows")]
                    if ui
                        .radio_value(engine, crate::domain::ScanEngineType::Mft, "MFT 直接读取")
                        .clicked()
                    {
                        tracing::info!("扫描引擎切换为：MFT 直接读取");
                    }
                    #[cfg(target_os = "windows")]
                    if ui
                        .radio_value(engine, crate::domain::ScanEngineType::Usn, "USN Journal")
                        .clicked()
                    {
                        tracing::info!("扫描引擎切换为：USN Journal");
                    }
                });
            });
    }

    pub(super) fn render_delete_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = &self.delete_confirm_path {
            let path_clone = path.clone();
            let mut show_dialog = true;
            egui::Window::new("确认删除")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.vertical(|ui| {
                        ui.add_space(10.0);
                        ui.label(egui::RichText::new("确定要删除以下内容吗？").strong());
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(path_clone.display().to_string())
                                .color(self.theme.text_secondary)
                                .small(),
                        );
                        ui.add_space(8.0);
                        if let Some(err) = &self.delete_error {
                            ui.colored_label(self.theme.danger, format!("错误：{}", err));
                            ui.add_space(8.0);
                        }
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("取消").clicked() {
                                    show_dialog = false;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("删除").color(self.theme.on_danger),
                                        )
                                            .fill(self.theme.danger),
                                    )
                                    .clicked()
                                {
                                    match delete_path(&path_clone) {
                                        Ok(_) => {
                                            tracing::info!(target: "treesize::gui", "已删除：{}", path_clone.display());
                                            show_dialog = false;
                                            self.delete_confirm_path = None;
                                            self.delete_error = None;

                                            {
                                                let mut s = self.state.lock().unwrap();
                                                if let Some(node) = s.node.as_mut() {
                                                    Arc::make_mut(node).remove_path(&path_clone);
                                                    tracing::debug!(target: "treesize::gui", "增量刷新完成");
                                                }
                                            }

                                            self.cache_generation = 0;
                                            self.cached_top_files = None;
                                            self.cached_top_dirs = None;
                                            self.cached_classify = None;
                                            self.cached_duplicates = None;
                                            self.cached_all_files = None;
                                        },
                                        Err(e) => {
                                            tracing::error!(target: "treesize::gui", "删除失败：{}", e);
                                            self.delete_error = Some(e);
                                        },
                                    }
                                }
                            });
                        });
                        ui.add_space(10.0);
                    });
                });
            if !show_dialog {
                self.delete_confirm_path = None;
                self.delete_error = None;
            }
        }
    }

    pub(super) fn render_status_bar(&self, ctx: &egui::Context) {
        let snapshot: Snapshot = self.get_snapshot();
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            egui::Frame::none()
                .fill(self.theme.bg_surface)
                .inner_margin(egui::Margin::symmetric(8.0, 4.0))
                .show(ui, |ui| {
                    // 扫描中显示进度条（使用 bytes_scanned / (1MB) 估算进度保持动画）
                    if snapshot.running {
                        let bar_height = 3.0;
                        let avail = ui.available_width();
                        let (bar_rect, _) =
                            ui.allocate_exact_size(egui::Vec2::new(avail, bar_height), egui::Sense::hover());
                        ui.painter().rect_filled(bar_rect, 1.5, self.theme.progress_track);
                        if snapshot.progress.bytes_scanned > 0 {
                            let pct = ((snapshot.progress.bytes_scanned as f64 / 1_000_000.0).min(1.0)) as f32;
                            let fill_rect = egui::Rect::from_min_size(
                                bar_rect.min,
                                egui::Vec2::new(bar_rect.width() * pct.max(0.02), bar_height),
                            );
                            ui.painter().rect_filled(fill_rect, 1.5, self.theme.progress_fill);
                        }
                        ui.add_space(2.0);
                    }

                    ui.horizontal(|ui| {
                        let (dot_color, status_text) = if snapshot.running {
                            (self.theme.warn, "扫描中")
                        } else if snapshot.error.is_some() {
                            (self.theme.danger, "错误")
                        } else if snapshot.stats.is_some() {
                            (self.theme.success, "完成")
                        } else {
                            (self.theme.text_dim, "就绪")
                        };
                        painter_dot(ui, dot_color);
                        ui.label(egui::RichText::new(status_text).color(dot_color).strong());
                        ui.separator();

                        if snapshot.running {
                            ui.label(format!(
                                "{} 文件 / {} 目录",
                                snapshot.progress.files_scanned, snapshot.progress.dirs_scanned
                            ));
                            ui.separator();
                            ui.label(format!("已扫描 {}", crate::domain::value_objects::ByteSize(snapshot.progress.bytes_scanned)));
                            ui.separator();
                            let path = &snapshot.progress.current_path;
                            let max_chars = 60;
                            let display = if path.chars().count() > max_chars {
                                let suffix: String = path
                                    .chars()
                                    .rev()
                                    .take(max_chars)
                                    .collect::<Vec<_>>()
                                    .into_iter()
                                    .rev()
                                    .collect();
                                format!("…{}", suffix)
                            } else {
                                path.clone()
                            };
                            ui.label(egui::RichText::new(display).color(self.theme.text_secondary));
                        } else if let Some(e) = &snapshot.error {
                            ui.colored_label(self.theme.danger, format!("错误：{e}"));
                        } else if let Some(stats) = &snapshot.stats {
                            ui.label(format!(
                                "{} 文件 / {} 目录 / {}",
                                stats.total_files, stats.total_dirs, stats.total_size
                            ));
                            ui.separator();
                            ui.label(format!("耗时 {} ms", stats.elapsed_ms));
                        }
                    });
                });
        });
    }

    pub(super) fn render_tab_bar(&mut self, ui: &mut egui::Ui) {
        egui::Frame::none()
            .fill(self.theme.bg_primary)
            .inner_margin(egui::Margin::symmetric(4.0, 4.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    use Tab::*;
                    // 顺序必须与 Tab::group() 的分组一致，保证每组连续渲染，
                    // 否则分组标签会在 Tab 栏重复出现（见 docs/11 审查报告 U1）
                    let tabs = [
                        Dashboard, Tree, Treemap, TopFiles, Classify, Trend, Duplicates, Waste, Collect, Compare,
                    ];
                    let mut prev_group: Option<usize> = None;
                    for tab in tabs {
                        let g = tab.group();
                        // 跨组时插入分隔线
                        if prev_group.is_some() && prev_group != Some(g) {
                            ui.separator();
                        }
                        if prev_group != Some(g) {
                            // 显示组标签
                            ui.label(
                                egui::RichText::new(TAB_GROUP_LABELS[g])
                                    .color(self.theme.group_label)
                                    .small(),
                            );
                            prev_group = Some(g);
                        }

                        let selected = self.selected_tab == tab;
                        let badge = self.tab_badge(tab);
                        render_tab_button(ui, tab.label(), selected, badge, &self.theme, |ui| {
                            self.selected_tab = tab;
                            let _ = ui;
                        });
                    }
                });
            });
    }
}

fn delete_path(path: &std::path::Path) -> Result<(), String> {
    if path.is_dir() {
        std::fs::remove_dir_all(path).map_err(|e| format!("删除目录失败：{}", e))
    } else if path.is_file() {
        std::fs::remove_file(path).map_err(|e| format!("删除文件失败：{}", e))
    } else {
        Err("路径不存在".to_string())
    }
}

/// 检测系统是否为深色主题模式
pub(super) fn detect_system_dark_mode() -> bool {
    #[cfg(target_os = "windows")]
    {
        // 通过 reg.exe 查询 Windows 主题设置
        if let Ok(output) = std::process::Command::new("reg")
            .args([
                "query",
                "HKCU\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                "/v",
                "AppsUseLightTheme",
            ])
            .output()
        {
            let s = String::from_utf8_lossy(&output.stdout);
            // 输出类似: AppsUseLightTheme  REG_DWORD  0x1
            if let Some(part) = s.split_whitespace().last() {
                if let Ok(val) = u32::from_str_radix(part.trim_start_matches("0x"), 16) {
                    return val == 0; // 0 = 深色, 1 = 浅色
                }
            }
        }
    }
    // 默认返回深色主题
    true
}
