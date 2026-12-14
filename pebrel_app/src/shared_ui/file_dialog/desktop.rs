use std::path::PathBuf;

use rfd::FileDialog;

use super::FileFilter;

pub(super) fn pick_file_unowned(title: &str, filters: &[FileFilter]) -> Option<PathBuf> {
    let mut dialog = FileDialog::new().set_title(title);
    for filter in filters {
        dialog = dialog.add_filter(filter.name, filter.extensions);
    }
    dialog.pick_file()
}
