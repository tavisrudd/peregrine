use std::str::FromStr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Height {
    Rows(usize),
    Percent(usize),
    Auto,
}

impl FromStr for Height {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        const INVALID: &str = "height must be positive rows, 1% through 100%, or auto";
        let value = value.trim();
        if value == "auto" {
            return Ok(Self::Auto);
        }
        if let Some(percent) = value.strip_suffix('%') {
            return percent
                .parse::<usize>()
                .ok()
                .filter(|percent| (1..=100).contains(percent))
                .map(Self::Percent)
                .ok_or(INVALID);
        }
        value
            .parse::<usize>()
            .ok()
            .filter(|rows| *rows > 0)
            .map(Self::Rows)
            .ok_or(INVALID)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct InlineRegion {
    pub(super) shell_cursor: (usize, usize),
    pub(super) origin: usize,
    pub(super) height: usize,
    pub(super) scroll: usize,
}

impl InlineRegion {
    pub(super) fn resolve(
        request: Height,
        width: usize,
        height: usize,
        cursor: (usize, usize),
    ) -> Option<Self> {
        if height < 3 || width == 0 {
            return None;
        }

        let max_region_height = height - 1;
        let requested_height = match request {
            Height::Rows(rows) => rows,
            Height::Percent(percent) => {
                let percent = percent.min(100);
                (height / 100) * percent + (height % 100) * percent / 100
            }
            Height::Auto => 10
                .max(height / 2)
                .max(height.saturating_sub(cursor.1.saturating_add(1))),
        };
        let region_height = requested_height.clamp(2, max_region_height);

        let cursor_after = cursor.1 as u128 + 1;
        let scroll = cursor_after
            .saturating_add(region_height as u128)
            .saturating_sub(height as u128) as usize;
        let origin = cursor_after.saturating_sub(scroll as u128) as usize;
        let shell_row = origin.saturating_sub(1);

        Some(Self {
            shell_cursor: (cursor.0.min(width - 1), shell_row),
            origin,
            height: region_height,
            scroll,
        })
    }
}

/// One UI terminal's presentation allocation. Window and canvas coordinates
/// remain local; the transport and its cleanup guard share this owner.
#[derive(Default)]
pub(super) struct Presentation {
    pub(super) requested: Option<Height>,
    pub(super) inline: Option<InlineRegion>,
    pub(super) physical: Option<(u16, u16)>,
    pub(super) changed: bool,
    pub(super) cursor_row: Option<usize>,
}

impl Presentation {
    pub(super) fn enter(&mut self, output: &mut impl std::io::Write) -> std::io::Result<bool> {
        let Some(height) = self.requested else {
            return Ok(true);
        };
        let (width, rows) = crossterm::terminal::size()?;
        self.physical = Some((width, rows));
        let cursor_result = {
            crossterm::cursor::position_with_timeout(output, std::time::Duration::from_millis(100))
        };
        let cursor = match cursor_result {
            Ok(cursor) => cursor,
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => return Ok(true),
            Err(error) => return Err(error),
        };
        let Some(region) = InlineRegion::resolve(
            height,
            width as usize,
            rows as usize,
            (
                cursor.0.min(width.saturating_sub(1)) as usize,
                cursor.1.min(rows.saturating_sub(1)) as usize,
            ),
        ) else {
            return Ok(true);
        };
        self.inline = Some(region);
        self.changed = true;
        Self::reserve(output, region, rows as usize)?;
        self.cursor_row = Some(region.origin);
        Ok(false)
    }

    fn reserve(
        output: &mut impl std::io::Write,
        region: InlineRegion,
        terminal_rows: usize,
    ) -> std::io::Result<()> {
        use crossterm::{cursor::MoveTo, queue, style::Print};
        if region.scroll > 0 {
            queue!(output, MoveTo(0, terminal_rows.saturating_sub(1) as u16))?;
            for _ in 0..region.scroll {
                queue!(output, Print("\r\n"))?;
            }
        }
        queue!(output, MoveTo(0, region.origin as u16))?;
        output.flush()
    }

    pub(super) fn leave(&mut self, output: &mut impl std::io::Write) -> std::io::Result<()> {
        let Some(region) = self.inline else {
            return Ok(());
        };
        let rows = self.physical.map_or(0, |size| size.1 as usize);
        let clear = clear_rows(
            output,
            region.origin,
            region.height.min(rows.saturating_sub(region.origin)),
        );
        let restore = crossterm::execute!(
            output,
            crossterm::cursor::MoveTo(region.shell_cursor.0 as u16, region.shell_cursor.1 as u16)
        );
        clear.and(restore)?;
        self.inline = None;
        Ok(())
    }

    pub(super) fn resize(
        &mut self,
        output: &mut impl std::io::Write,
        size: (u16, u16),
    ) -> std::io::Result<bool> {
        if self.physical == Some(size) {
            return Ok(false);
        }
        let old_size = self.physical.replace(size);
        let Some(old) = self.inline else {
            return Ok(false);
        };
        let fallback = -(old_size.map_or(0, |old| old.1.saturating_sub(size.1)) as i128);
        let offset = if let Some(before) = self.cursor_row {
            // Reflow can move normal-screen contents. The cursor report locates
            // the shell relative to the last known physical cursor, including a
            // reservation made before another rapid resize.
            match crossterm::cursor::position_with_timeout(
                output,
                std::time::Duration::from_millis(100),
            ) {
                Ok((_, row)) => row as i128 - before as i128,
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => fallback,
                Err(error) => return Err(error),
            }
        } else {
            fallback
        };
        let cursor = (
            old.shell_cursor.0,
            (old.shell_cursor.1 as i128 + offset).clamp(0, size.1.saturating_sub(1) as i128)
                as usize,
        );
        // A live inline session keeps its normal-screen lifecycle even when
        // resized below the startup minimum. Its body may shrink to zero.
        let region = InlineRegion::resolve(
            self.requested.unwrap(),
            size.0 as usize,
            size.1 as usize,
            cursor,
        )
        .unwrap_or(InlineRegion {
            shell_cursor: (cursor.0.min(size.0.saturating_sub(1) as usize), 0),
            origin: usize::from(size.1 > 0),
            height: size.1.saturating_sub(1) as usize,
            scroll: 0,
        });
        clear_rows(
            output,
            old.origin,
            old.height.min((size.1 as usize).saturating_sub(old.origin)),
        )?;
        self.inline = Some(region);
        self.changed = true;
        Self::reserve(output, region, size.1 as usize)?;
        self.cursor_row = Some(region.origin);
        Ok(true)
    }

    pub(super) fn origin(&self) -> usize {
        self.inline.map_or(0, |region| region.origin)
    }

    pub(super) fn frame_size(&self, physical: (u16, u16)) -> (u16, u16) {
        self.inline
            .map_or(physical, |region| (physical.0, region.height as u16))
    }
}

/// Clear the allocated terminal rows for initial paint, resize or cleanup.
pub(super) fn clear_rows(
    output: &mut impl std::io::Write,
    origin: usize,
    height: usize,
) -> std::io::Result<()> {
    use crossterm::{
        cursor::MoveTo,
        queue,
        style::Print,
        terminal::{Clear, ClearType},
    };
    queue!(output, Print("\x1b[0m"))?;
    for row in origin..origin.saturating_add(height) {
        queue!(output, MoveTo(0, row as u16), Clear(ClearType::CurrentLine))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Height, InlineRegion};
    use std::str::FromStr;

    #[test]
    fn failed_cleanup_retains_the_region_for_retry() {
        use std::io::{self, Write};
        struct Lost;
        impl Write for Lost {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let region = InlineRegion::resolve(Height::Rows(8), 80, 24, (3, 2)).unwrap();
        let mut presentation = super::Presentation {
            requested: Some(Height::Rows(8)),
            inline: Some(region),
            physical: Some((80, 24)),
            ..super::Presentation::default()
        };
        assert!(presentation.leave(&mut Lost).is_err());
        assert_eq!(presentation.inline, Some(region));
        presentation.leave(&mut Vec::new()).unwrap();
        assert!(presentation.inline.is_none());
    }

    #[test]
    fn parses_rows_percentages_and_auto() {
        assert_eq!(Height::from_str("8").unwrap(), Height::Rows(8));
        assert_eq!(Height::from_str(" 45% ").unwrap(), Height::Percent(45));
        assert_eq!(Height::from_str("auto").unwrap(), Height::Auto);
    }

    #[test]
    fn rejects_malformed_and_out_of_range_heights() {
        for value in ["", "0", "-2", "0%", "101%", "2.5", "AUTO", "ten"] {
            let error = Height::from_str(value).unwrap_err();
            assert!(!error.to_string().is_empty(), "{value:?}");
        }
    }

    #[test]
    fn rows_and_percentages_are_clamped_to_a_usable_region() {
        assert_eq!(
            InlineRegion::resolve(Height::Rows(1), 80, 20, (7, 4))
                .unwrap()
                .height,
            2
        );
        assert_eq!(
            InlineRegion::resolve(Height::Rows(50), 80, 20, (7, 4))
                .unwrap()
                .height,
            19
        );
        assert_eq!(
            InlineRegion::resolve(Height::Percent(50), 80, 9, (7, 1))
                .unwrap()
                .height,
            4
        );
        assert_eq!(
            InlineRegion::resolve(Height::Percent(1), 80, 3, (7, 1))
                .unwrap()
                .height,
            2
        );
    }

    #[test]
    fn auto_accounts_for_height_and_cursor_position() {
        let top = InlineRegion::resolve(Height::Auto, 80, 40, (7, 4)).unwrap();
        assert_eq!(top.height, 35);
        assert_eq!(top.scroll, 0);
        assert_eq!(top.origin, 5);
        assert_eq!(top.shell_cursor, (7, 4));

        let bottom = InlineRegion::resolve(Height::Auto, 80, 40, (7, 39)).unwrap();
        assert_eq!(bottom.height, 20);
        assert_eq!(bottom.scroll, 20);
        assert_eq!(bottom.shell_cursor.1, 19);
    }

    #[test]
    fn scrolls_a_region_up_to_keep_the_shell_cursor_below_it() {
        let region = InlineRegion::resolve(Height::Rows(8), 80, 20, (90, 18)).unwrap();
        assert_eq!(region.scroll, 7);
        assert_eq!(region.origin, 12);
        assert_eq!(region.shell_cursor, (79, 11));
    }

    #[test]
    fn returns_no_region_when_the_terminal_is_too_small() {
        assert_eq!(InlineRegion::resolve(Height::Rows(8), 80, 2, (0, 0)), None);
        assert_eq!(InlineRegion::resolve(Height::Rows(8), 0, 20, (0, 0)), None);
    }

    #[test]
    fn tiny_dimensions_clamp_without_underflow() {
        let region = InlineRegion::resolve(Height::Rows(1), 1, 3, (9, 0)).unwrap();
        assert_eq!(region.height, 2);
        assert_eq!(region.shell_cursor, (0, 0));
        assert_eq!(region.origin, 1);
        assert_eq!(region.scroll, 0);
    }

    #[test]
    fn extreme_cursor_coordinates_do_not_underflow() {
        let region =
            InlineRegion::resolve(Height::Percent(usize::MAX), 1, 3, (usize::MAX, usize::MAX))
                .unwrap();
        assert_eq!(region.height, 2);
        assert_eq!(region.shell_cursor, (0, 0));
        assert_eq!(region.origin, 1);
        assert_eq!(region.scroll, usize::MAX);
    }
}
