//! 收集面板渲染与收集操作（从 app.rs 拆出，纯搬移）

use super::super::widgets::{render_empty_state, stat_card};
use super::TreeSizeApp;
use crate::domain::value_objects::ByteSize;

impl TreeSizeApp {
    pub(super) fn render_collect(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("添加目录").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        self.collect_path(path);
                    }
                }
                if ui.button("添加文件").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_file() {
                        self.collect_path(path);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.drag_collector.items.is_empty() {
                        let marked = self.drag_collector.marked_count();
                        if marked > 0
                            && ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(format!("删除已标记（{}）", marked))
                                            .color(self.theme.on_danger),
                                    )
                                    .fill(self.theme.danger),
                                )
                                .clicked()
                        {
                            self.delete_marked_collected();
                        }
                        if ui.button("清空全部").clicked() {
                            self.drag_collector.clear();
                        }
                    }
                });
            });

            ui.add_space(8.0);

            if self.drag_collector.items.is_empty() {
                ui.add_space(20.0);
                render_empty_state(
                    ui,
                    &self.theme,
                    "暂无收集文件",
                    "点击上方「添加目录」或「添加文件」按钮选择要管理的项目",
                );
                return;
            }

            ui.horizontal(|ui| {
                stat_card(
                    ui,
                    "已收集",
                    &self.drag_collector.items.len().to_string(),
                    self.theme.accent,
                    &self.theme,
                );
                stat_card(
                    ui,
                    "总大小",
                    &ByteSize(self.drag_collector.total_size).to_string(),
                    self.theme.text_primary,
                    &self.theme,
                );
                let marked = self.drag_collector.marked_count();
                stat_card(
                    ui,
                    "待删除",
                    &marked.to_string(),
                    if marked > 0 {
                        self.theme.danger
                    } else {
                        self.theme.text_secondary
                    },
                    &self.theme,
                );
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);

            let mut remove_idx = None;
            let mut toggle_mark_idx = None;
            egui::Grid::new("collect_grid")
                .striped(true)
                .min_col_width(80.0)
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("名称").strong().color(self.theme.text_primary));
                    ui.label(egui::RichText::new("大小").strong().color(self.theme.text_primary));
                    ui.label(egui::RichText::new("类型").strong().color(self.theme.text_primary));
                    ui.label(egui::RichText::new("路径").strong().color(self.theme.text_primary));
                    ui.label(egui::RichText::new("操作").strong().color(self.theme.text_primary));
                    ui.end_row();

                    let items_snapshot: Vec<_> = self
                        .drag_collector
                        .items
                        .iter()
                        .map(|item| {
                            (
                                item.name.clone(),
                                item.size,
                                item.is_dir,
                                item.path.clone(),
                                item.marked_for_deletion,
                            )
                        })
                        .collect();

                    for (i, (name, size, is_dir, path, marked)) in items_snapshot.iter().enumerate() {
                        let icon = if *is_dir { "文件夹" } else { "文件" };
                        ui.label(format!("{} {}", icon, name));
                        ui.label(ByteSize(*size).to_string());
                        let type_text = if *is_dir { "目录" } else { "文件" };
                        ui.label(type_text);
                        ui.label(
                            egui::RichText::new(path.display().to_string())
                                .color(self.theme.text_secondary)
                                .small(),
                        );
                        ui.horizontal(|ui| {
                            let mark_label = if *marked { "已标记" } else { "标记删除" };
                            if ui.button(mark_label).clicked() {
                                toggle_mark_idx = Some(i);
                            }
                            if ui.button("移除").clicked() {
                                remove_idx = Some(i);
                            }
                        });
                        ui.end_row();
                    }
                });

            if let Some(idx) = remove_idx {
                self.drag_collector.remove(idx);
            }
            if let Some(idx) = toggle_mark_idx {
                if self
                    .drag_collector
                    .items
                    .get(idx)
                    .map(|i| i.marked_for_deletion)
                    .unwrap_or(false)
                {
                    self.drag_collector.unmark_for_deletion(idx);
                } else {
                    self.drag_collector.mark_for_deletion(idx);
                }
            }
        });
    }

    pub(super) fn collect_path(&mut self, path: std::path::PathBuf) {
        let is_dir = path.is_dir();
        let size = if is_dir {
            dir_size_recursive(&path, 64)
        } else {
            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
        };
        let mut item = crate::domain::CollectedItem::new(path).with_size(size);
        if is_dir {
            item = item.as_dir();
        }
        self.drag_collector.add(item);
    }

    pub(super) fn delete_marked_collected(&mut self) {
        let marked: Vec<_> = self
            .drag_collector
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.marked_for_deletion)
            .map(|(_, item)| item.path.clone())
            .collect();

        if marked.is_empty() {
            return;
        }

        if let Some(path) = marked.into_iter().next() {
            self.delete_confirm_path = Some(path);
            self.delete_error = None;
        }
    }
}

/// 迭代计算目录大小，max_depth 限制递归深度（防止栈溢出/无限循环）
pub(super) fn dir_size_recursive(path: &std::path::Path, max_depth: usize) -> u64 {
    let mut total = 0u64;
    let mut stack: Vec<(std::path::PathBuf, usize)> = Vec::new();
    stack.push((path.to_path_buf(), 0));

    while let Some((dir_path, depth)) = stack.pop() {
        if depth > max_depth {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&dir_path) {
            for entry in entries.flatten() {
                let child_path = entry.path();
                if child_path.is_dir() {
                    stack.push((child_path, depth + 1));
                } else if let Ok(meta) = entry.metadata() {
                    total += meta.len();
                }
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::dir_size_recursive;

    #[test]
    fn dir_size_recursive_depth_limit() {
        // 创建一个深层嵌套的临时目录结构
        let dir = std::env::temp_dir().join("treesize_test_depth");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // /depth_test/sub1/sub2/sub3/file.txt
        let sub1 = dir.join("sub1");
        std::fs::create_dir_all(&sub1).unwrap();
        let sub2 = sub1.join("sub2");
        std::fs::create_dir_all(&sub2).unwrap();
        let sub3 = sub2.join("sub3");
        std::fs::create_dir_all(&sub3).unwrap();
        std::fs::write(sub3.join("file.txt"), b"hello").unwrap();

        // max_depth = 0: 只扫描根，不考虑子目录
        let size_depth0 = dir_size_recursive(&dir, 0);
        assert_eq!(size_depth0, 0, "depth 0 不应扫描子目录");

        // max_depth = 3: 应能扫到 file.txt
        let size_depth3 = dir_size_recursive(&dir, 3);
        assert_eq!(size_depth3, 5, "depth 3 应能扫到 file.txt");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
