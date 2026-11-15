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
        let rows = self.physical.map_or_default(|size| size.1 as usize);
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
        let fallback = -(old_size.map_or_default(|old| old.1.saturating_sub(size.1)) as i128);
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
        self.inline.map_or_default(|region| region.origin)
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
mod tests;
