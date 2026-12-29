//! Open/Save shortcuts. The ordinary entry filter keeps .lnk candidates because a shortcut may open a folder (issue 1298).
//! Only the listing knows their paths. Read the links off the UI thread and reuse their targets across file type changes.

use super::{Context, Entry, Filter, FolderView, HashMap, Path, PathBuf, Task};
#[cfg(windows)]
use gpui::AppContext;
use rf_core::entry::matches_patterns;

#[derive(Default)]
pub(super) struct Targets {
    by_index: HashMap<u32, Option<(PathBuf, bool)>>,
    read: Option<Task<()>>,
}

fn restricted(filter: &Filter) -> bool {
    cfg!(windows) && !filter.folders_only && !filter.patterns.is_empty()
        && !filter.patterns.split(';').any(|p| matches!(p.trim(), "*" | "*.*") || p.trim().eq_ignore_ascii_case("*.lnk"))
}

fn matches_link(patterns: &str, entry: &Entry, target: Option<&(PathBuf, bool)>) -> bool {
    // A caller can also ask for .lnk files themselves.
    let explicit = patterns.split(';').any(|p| {
        p.trim().rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("lnk")) && matches_patterns(p, &entry.name)
    });
    explicit || target.is_some_and(|(path, folder)| {
        *folder || path.file_name().is_some_and(|name| matches_patterns(patterns, &name.to_string_lossy()))
    })
}

impl Targets {
    pub(super) fn active(&self) -> bool {
        self.read.is_some()
    }

    pub(super) fn keeps(&self, i: u32, e: &Entry, filter: &Filter) -> bool {
        !self.active() || &*e.ext != "lnk" || e.is_cloud_placeholder() || !restricted(filter)
            || matches_link(&filter.patterns, e, self.by_index.get(&i).and_then(Option::as_ref))
    }
}

impl FolderView {
    /// The name box may still suggest a shortcut which the chosen type has just hidden.
    #[cfg(windows)]
    pub(crate) fn hides_picker_link(&self, path: &Path) -> bool {
        if !super::is_lnk(path) || !restricted(&self.filter) {
            return false;
        }
        self.picker_links.by_index.keys().any(|&i| {
            let Some(entry) = self.entries.get(i as usize) else { return false };
            path.file_name().is_some_and(|name| name == &*entry.name)
                && path.parent() == self.parent_of(i) && !self.picker_links.keeps(i, entry, &self.filter)
        })
    }

    pub(super) fn read_picker_links(&mut self, cx: &mut Context<Self>) {
        // Dropping the old task also drops its reply. The same index can name another file after a reload.
        self.picker_links = Targets::default();
        #[cfg(windows)]
        if restricted(&self.filter) {
            let links: Vec<_> = self.entries.iter().enumerate()
                .filter(|(_, e)| &*e.ext == "lnk" && !e.is_cloud_placeholder())
                .filter_map(|(i, e)| self.parent_of(i as u32).map(|dir| (i as u32, dir.join(&*e.name))))
                .collect();
            if links.is_empty() {
                return;
            }
            self.picker_links.read = Some(cx.spawn(async move |this, cx| {
                let targets = cx.background_spawn(async move {
                    links.into_iter().map(|(i, path)| (i, rf_win::shortcut::filter_target(&path))).collect()
                }).await;
                let _ = this.update(cx, |view, cx| {
                    view.picker_links.by_index = targets;
                    view.rebuild_visible();
                    cx.notify();
                });
            }));
        }
    }
}

/// A side column is already read on a background thread.
pub(super) fn filter_column(entries: &mut Vec<Entry>, dir: &Path, filter: &Filter) {
    #[cfg(windows)]
    if restricted(filter) {
        entries.retain(|e| {
            if &*e.ext != "lnk" || e.is_cloud_placeholder() {
                return true;
            }
            let target = rf_win::shortcut::filter_target(&dir.join(&*e.name));
            matches_link(&filter.patterns, e, target.as_ref())
        });
    }
}

#[cfg(all(windows, test))]
mod tests {
    use super::{Entry, Filter, PathBuf, filter_column, matches_link, restricted};
    use rf_core::entry::EntryKind;

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 0, 0, 0, 0)
    }

    #[test]
    fn changing_type_matches_the_target_and_keeps_folder_links() {
        let link = file("notes.txt.lnk");
        let target = (PathBuf::from(r"C:\work\Project.HAS"), false);
        let folder = (PathBuf::from(r"C:\work\Reports.txt"), true);
        assert!(matches_link("*.has", &link, Some(&target)));
        assert!(matches_link("*.txt; Pro?ect.has", &link, Some(&target)));
        assert!(!matches_link("*.txt", &link, Some(&target)));
        assert!(!matches_link("notes*", &link, Some(&target)));
        assert!(matches_link("*.has", &link, Some(&folder)));
        assert!(!matches_link("*.has", &link, None));
        assert!(matches_link("*.lnk", &link, None));
    }

    #[test]
    fn unrestricted_and_folder_pickers_do_not_read_shortcuts() {
        for patterns in ["", "*", "*.*", "*.txt; *.*", "*.LNK"] {
            assert!(!restricted(&Filter { patterns: patterns.into(), ..Default::default() }));
        }
        assert!(!restricted(&Filter { patterns: "*.txt".into(), folders_only: true, ..Default::default() }));
    }

    #[test]
    fn a_column_filters_real_shortcuts_by_the_target_recorded_in_each_link() {
        let dir = std::env::temp_dir().join(format!("rf-picker-links-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Projects.txt")).unwrap();
        std::fs::write(dir.join("Book.XLSX"), b"").unwrap();
        std::fs::write(dir.join("Other.txt"), b"").unwrap();
        for (name, target) in [("folder.lnk", "Projects.txt"), ("book.lnk", "Book.XLSX"), ("other.xlsx.lnk", "Other.txt")] {
            rf_win::shortcut::create(&dir.join(name), &dir.join(target)).unwrap();
        }
        std::fs::write(dir.join("broken.lnk"), b"invalid").unwrap();
        let mut entries = vec![file("folder.lnk"), file("book.lnk"), file("other.xlsx.lnk"), file("broken.lnk")];
        filter_column(&mut entries, &dir, &Filter { patterns: "*.xlsx".into(), ..Default::default() });
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(entries.iter().map(|e| &*e.name).collect::<Vec<_>>(), ["folder.lnk", "book.lnk"]);
    }
}
