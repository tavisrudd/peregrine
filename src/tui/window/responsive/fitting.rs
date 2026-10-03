//! Measured-item fitting and ephemeral full-frame requests.
//! Text storage, wrapping, painting and painted hit records remain local.

use super::ResponsivePolicy;

pub(in crate::tui) trait MeasuredItems {
    fn len(&self) -> usize;
    fn cells(&self, index: usize) -> usize;
    fn narrow(&mut self, index: usize, cells: usize);
    fn remove(&mut self, index: usize);
}

pub(in crate::tui) struct EntryRetention {
    pub count: usize,
    pub ellipsis: bool,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct FileInfoSpace {
    pub content_cells: usize,
    pub modeline_row: usize,
    pub has_modeline: bool,
    space: usize,
}

pub(in crate::tui) struct FileInfoRows {
    pub field_rows: usize,
    pub log_count: usize,
    pub log_start: usize,
    pub show_section: bool,
}

pub(in crate::tui) struct ModalRequest {
    pub columns: usize,
    pub rows: usize,
    pub yes_bytes: usize,
    pub no_bytes: usize,
}

pub(in crate::tui) struct ModalSpace {
    columns: usize,
    rows: usize,
    least: usize,
    outer: usize,
    pub inner: usize,
    buttons_row: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) struct ModalLayout {
    pub top: usize,
    pub left: usize,
    pub outer: usize,
    pub inner: usize,
    pub target_rows: usize,
    pub blank: bool,
    pub buttons_row: bool,
    pub box_rows: usize,
}

impl ResponsivePolicy {
    pub(in crate::tui) fn fit_header(items: &mut impl MeasuredItems, columns: usize) {
        fn width(items: &impl MeasuredItems) -> usize {
            (0..items.len())
                .map(|index| items.cells(index))
                .sum::<usize>()
                + items.len().saturating_sub(1) * 3
        }
        let middle = items.len().saturating_sub(2);
        for limit in [8, 1] {
            if width(items) > columns {
                for index in 1..1 + middle {
                    items.narrow(index, limit);
                }
            }
        }
        while width(items) > columns && items.len() > 2 {
            items.remove(1);
        }
        if width(items) > columns && items.len() > 1 {
            items.narrow(0, (columns / 3).max(4));
            items.narrow(items.len() - 1, (columns / 2).max(4));
        }
        while width(items) > columns {
            let candidate = (0..items.len())
                .filter(|index| items.cells(*index) > 1)
                .max_by_key(|index| items.cells(*index));
            if let Some(index) = candidate {
                let current = items.cells(index);
                let excess = width(items) - columns;
                items.narrow(index, current.saturating_sub(excess).max(1));
            } else if items.len() > 1 {
                items.remove(1);
            } else {
                break;
            }
        }
    }

    pub(in crate::tui) fn retain_entries(
        head_cells: usize,
        entries: impl Clone + ExactSizeIterator<Item = usize>,
        separator_cells: usize,
        ellipsis_cells: usize,
        columns: usize,
    ) -> EntryRetention {
        let count = entries.len();
        let total =
            head_cells + entries.clone().sum::<usize>() + separator_cells * count.saturating_sub(1);
        if total <= columns {
            return EntryRetention {
                count,
                ellipsis: false,
            };
        }
        let mut used = head_cells;
        let mut retained = 0;
        for (index, cells) in entries.enumerate() {
            let next = used + if index == 0 { 0 } else { separator_cells } + cells;
            if (next + separator_cells + ellipsis_cells > columns && index + 1 < count)
                || next > columns
            {
                break;
            }
            retained += 1;
            used = next;
        }
        EntryRetention {
            count: retained,
            ellipsis: true,
        }
    }

    pub(in crate::tui) fn file_info_space(columns: usize, rows: usize) -> FileInfoSpace {
        let modeline_row = rows.saturating_sub(2);
        FileInfoSpace {
            content_cells: columns.saturating_sub(1),
            modeline_row,
            has_modeline: rows >= 2,
            space: modeline_row.saturating_sub(1),
        }
    }

    pub(in crate::tui) fn file_info_rows(
        space: FileInfoSpace,
        field_rows: usize,
        git_entries: usize,
    ) -> FileInfoRows {
        let log_count = git_entries
            .min(5)
            .min(space.space.saturating_sub(field_rows + 1));
        let log_start = space.modeline_row.saturating_sub(log_count + 1);
        FileInfoRows {
            field_rows: if log_count > 0 {
                log_start.saturating_sub(1)
            } else {
                space.space
            },
            log_count,
            log_start,
            show_section: log_count > 0 && log_start > 0 && log_start < space.modeline_row,
        }
    }

    pub(in crate::tui) fn file_info_date(content_cells: usize) -> bool {
        content_cells >= 56
    }

    pub(in crate::tui) fn modal_space(request: ModalRequest) -> Option<ModalSpace> {
        let rows = request.rows.saturating_sub(1);
        let outer = if request.columns > 24 {
            (request.columns - 4).min(76)
        } else {
            request.columns
        };
        let inner = outer.checked_sub(4).filter(|inner| *inner > 0)?;
        let buttons_row = request.yes_bytes + 2 + request.no_bytes <= inner;
        let least = 3 + if buttons_row { 1 } else { 2 };
        if rows < least {
            return None;
        }
        Some(ModalSpace {
            columns: request.columns,
            rows,
            least,
            outer,
            inner,
            buttons_row,
        })
    }

    pub(in crate::tui) fn modal_layout(space: ModalSpace, wrapped_rows: usize) -> ModalLayout {
        let target_rows = wrapped_rows.min(space.rows - space.least + 1);
        let blank = space.rows > space.least - 1 + target_rows;
        let box_rows = space.least - 1 + target_rows + usize::from(blank);
        ModalLayout {
            top: (space.rows - box_rows) / 2,
            left: (space.columns - space.outer) / 2,
            outer: space.outer,
            inner: space.inner,
            target_rows,
            blank,
            buttons_row: space.buttons_row,
            box_rows,
        }
    }

    pub(in crate::tui) fn modal_button_column(
        left: usize,
        inner: usize,
        yes_bytes: usize,
        no_bytes: usize,
    ) -> usize {
        left + 2 + (inner - (yes_bytes + 2 + no_bytes)) / 2
    }

    pub(in crate::tui) fn modal_countdown_column(
        left: usize,
        outer: usize,
        countdown_bytes: usize,
    ) -> Option<usize> {
        (countdown_bytes + 6 <= outer).then(|| left + outer - 3 - countdown_bytes)
    }
}
