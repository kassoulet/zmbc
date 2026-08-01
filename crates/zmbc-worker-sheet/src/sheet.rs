//! Sheet composition + sharding.
//!
//! Cells are laid out in document order, left→right / top→bottom, `cols`
//! per row, and sharded into sheets of at most [`DEFAULT_MAX_CELLS_PER_SHEET`]
//! cells each (an 8×8 grid at the default `cols`). Sharding keeps the
//! composed RGBA buffer O(1) with respect to the input `.zmbc` length, so a
//! 500 MB capture produces ~40 MB of working memory instead of an unbounded
//! single-grid buffer.
//!
//! Each sheet is encoded via [`crate::encode::encode_sheet`] (WebP q75 with a
//! PNG8 exact-palette fallback) and described by a
//! [`SheetValidateOutcome`] layout record.

use serde::{Deserialize, Serialize};

use crate::encode::encode_sheet;
pub use crate::encode::SheetFormat;
use crate::extract::{CellData, ExtractResult};

/// Default maximum cells per sheet (8×8 = 64) — the fixed O(1) shard size.
pub const DEFAULT_MAX_CELLS_PER_SHEET: usize = 64;

/// Options controlling sheet composition.
#[derive(Debug, Clone)]
pub struct SheetOptions {
    /// Grid columns per sheet. Defaults to [`DEFAULT_MAX_CELLS_PER_SHEET`]'s
    /// square root shape via the extract default (8).
    pub cols: u32,
    /// Cell width in pixels.
    pub cell_w: u32,
    /// Cell height in pixels.
    pub cell_h: u32,
    /// Maximum number of cells per sheet. Defaults to 64.
    pub max_cells_per_sheet: usize,
    /// WebP lossy quality 0..=100. Defaults to 75.
    pub quality: u8,
}

impl Default for SheetOptions {
    fn default() -> Self {
        Self {
            cols: crate::extract::DEFAULT_COLS,
            cell_w: crate::extract::DEFAULT_CELL_W,
            cell_h: crate::extract::DEFAULT_CELL_H,
            max_cells_per_sheet: DEFAULT_MAX_CELLS_PER_SHEET,
            quality: 75,
        }
    }
}

impl SheetOptions {
    /// Derive options consistent with the given extraction options.
    pub fn from_extract(opts: &crate::extract::ExtractOptions, quality: u8) -> Self {
        Self {
            cols: opts.cols,
            cell_w: opts.cell_w,
            cell_h: opts.cell_h,
            max_cells_per_sheet: DEFAULT_MAX_CELLS_PER_SHEET,
            quality,
        }
    }
}

/// An encoded sheet shard.
#[derive(Debug, Clone)]
pub struct Sheet {
    /// 0-based index in file order; the layout record's `sheet_index`.
    pub index: usize,
    /// The codec that produced `bytes`.
    pub format: SheetFormat,
    /// Encoded sheet image (WebP or PNG8).
    pub bytes: Vec<u8>,
    /// The cells placed in this sheet, in document order.
    pub cells: Vec<CellData>,
    /// Number of grid columns this sheet was composed with.
    pub sheet_cols: u32,
    /// Number of grid rows actually present in this sheet's canvas.
    pub sheet_rows: u32,
}

/// Per-sheet layout descriptor (`<name>-thumbgrid-<i>.layout.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetValidateOutcome {
    pub sheet_index: usize,
    /// Cells placed in this sheet (≤ `max_cells_per_sheet`).
    pub cells_per_sheet: usize,
    pub sheet_cols: u32,
    pub sheet_rows: u32,
    pub cell_width: u32,
    pub cell_height: u32,
    pub total_sheets: usize,
    /// Total GOP count of the source (across all sheets), so a capped preview
    /// can be distinguished from the full set.
    pub total_gops: usize,
    /// Codec chosen by the min-wins rule for this sheet.
    pub format: SheetFormat,
    pub source: String,
    pub source_width: u32,
    pub source_height: u32,
    /// `source_width / source_height` rounded to 4 decimal places.
    pub aspect_ratio: f64,
}

impl SheetValidateOutcome {
    /// Build the layout record for sheet `index` of `total_sheets` from the
    /// extraction result and the options used.
    pub fn new(
        index: usize,
        total_sheets: usize,
        sheet: &Sheet,
        result: &ExtractResult,
        opts: &SheetOptions,
    ) -> Self {
        Self {
            sheet_index: index,
            cells_per_sheet: sheet.cells.len(),
            sheet_cols: sheet.sheet_cols,
            sheet_rows: sheet.sheet_rows,
            cell_width: opts.cell_w,
            cell_height: opts.cell_h,
            total_sheets,
            total_gops: result.total_gops,
            format: sheet.format,
            source: result.source.clone(),
            source_width: result.source_width,
            source_height: result.source_height,
            aspect_ratio: result.aspect_ratio,
        }
    }
}

/// Compose the extracted cells into sharded, encoded sheets.
///
/// Returns the sheets in file order; callers pair sheet `i` with
/// [`SheetValidateOutcome::new`] to emit `<name>-thumbgrid-<i>.layout.json`.
pub fn generate_sheets(result: &ExtractResult, opts: &SheetOptions) -> Result<Vec<Sheet>, String> {
    if result.cells.is_empty() {
        return Err("no cells to compose".to_string());
    }
    if opts.cols == 0 || opts.max_cells_per_sheet == 0 {
        return Err("cols and max_cells_per_sheet must be > 0".to_string());
    }

    let mut sheets = Vec::new();
    let mut shard: Vec<CellData> = Vec::new();

    let flush = |shard: &mut Vec<CellData>, index: usize| -> Result<Sheet, String> {
        let sheet_cols = opts.cols;
        let rows_in_sheet = shard.len().div_ceil(opts.cols as usize) as u32;
        let canvas_w = opts.cell_w * sheet_cols;
        let canvas_h = opts.cell_h * rows_in_sheet;

        let mut canvas = vec![0u8; (canvas_w * canvas_h) as usize * 4];
        for (idx, cell) in shard.iter().enumerate() {
            let col = (idx as u32) % sheet_cols;
            let row = (idx as u32) / sheet_cols;
            blit(
                &mut canvas,
                canvas_w,
                canvas_h,
                opts.cell_w,
                opts.cell_h,
                col,
                row,
                &cell.rgba,
            );
        }

        let encoded = encode_sheet(&canvas, canvas_w, canvas_h, opts.quality)?;
        Ok(Sheet {
            index,
            format: encoded.format,
            bytes: encoded.bytes,
            cells: shard.clone(),
            sheet_cols,
            sheet_rows: rows_in_sheet,
        })
    };

    for cell in result.cells.iter().cloned() {
        shard.push(cell);
        if shard.len() >= opts.max_cells_per_sheet {
            sheets.push(flush(&mut shard, sheets.len())?);
            shard.clear();
        }
    }
    if !shard.is_empty() {
        sheets.push(flush(&mut shard, sheets.len())?);
    }

    Ok(sheets)
}

/// Blit `cell.rgba` into `canvas` at grid position (`col`, `row`).
#[allow(clippy::too_many_arguments)] // all dims are inherent to a 2D blit
fn blit(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    cell_w: u32,
    cell_h: u32,
    col: u32,
    row: u32,
    cell: &[u8],
) {
    let x0 = col * cell_w;
    let y0 = row * cell_h;
    for y in 0..cell_h {
        for x in 0..cell_w {
            let dst_x = x0 + x;
            let dst_y = y0 + y;
            if dst_x >= canvas_w || dst_y >= canvas_h {
                continue;
            }
            let src_idx = (y * cell_w + x) as usize * 4;
            let dst_idx = (dst_y * canvas_w + dst_x) as usize * 4;
            canvas[dst_idx..dst_idx + 4].copy_from_slice(&cell[src_idx..src_idx + 4]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::tests::build_two_gop_fixture;
    use crate::extract::{extract_keyframe_cells, ExtractOptions};

    fn two_gop_extract() -> ExtractResult {
        let bytes = build_two_gop_fixture();
        let opts = ExtractOptions {
            cols: 2,
            cell_w: 8,
            cell_h: 8,
            max_gops: 0,
        };
        extract_keyframe_cells(&bytes, &opts, "fixture.zmbc").unwrap()
    }

    #[test]
    fn single_sheet_under_limit() {
        let result = two_gop_extract();
        let opts = SheetOptions {
            cols: 2,
            cell_w: 8,
            cell_h: 8,
            max_cells_per_sheet: 64,
            quality: 75,
        };
        let sheets = generate_sheets(&result, &opts).unwrap();
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].index, 0);
        assert_eq!(sheets[0].cells.len(), 2);
        assert_eq!(sheets[0].sheet_cols, 2);
        assert_eq!(sheets[0].sheet_rows, 1);

        let outcome = SheetValidateOutcome::new(0, sheets.len(), &sheets[0], &result, &opts);
        assert_eq!(outcome.total_sheets, 1);
        assert_eq!(outcome.total_gops, 2);
        assert_eq!(outcome.cells_per_sheet, 2);
        assert_eq!(outcome.source, "fixture.zmbc");
        assert_eq!(outcome.aspect_ratio, 1.0);
    }

    #[test]
    fn shards_at_max_cells_per_sheet() {
        let bytes = build_two_gop_fixture();
        let opts = ExtractOptions {
            cols: 1,
            cell_w: 8,
            cell_h: 8,
            max_gops: 0,
        };
        let result = extract_keyframe_cells(&bytes, &opts, "multi.zmbc").unwrap();
        let sheet_opts = SheetOptions {
            cols: 1,
            cell_w: 8,
            cell_h: 8,
            max_cells_per_sheet: 1,
            quality: 75,
        };
        let sheets = generate_sheets(&result, &sheet_opts).unwrap();
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[0].index, 0);
        assert_eq!(sheets[1].index, 1);
        assert_eq!(sheets[0].cells.len(), 1);
        assert_eq!(sheets[1].cells.len(), 1);

        let o0 = SheetValidateOutcome::new(0, 2, &sheets[0], &result, &sheet_opts);
        let o1 = SheetValidateOutcome::new(1, 2, &sheets[1], &result, &sheet_opts);
        assert_eq!(o0.sheet_index, 0);
        assert_eq!(o1.sheet_index, 1);
        assert_eq!(o0.total_sheets, 2);
        assert_eq!(o1.total_sheets, 2);
    }

    #[test]
    fn empty_result_rejected() {
        let opts = SheetOptions::default();
        let result = ExtractResult {
            cells: vec![],
            total_gops: 0,
            source_width: 0,
            source_height: 0,
            aspect_ratio: 0.0,
            source: "empty.zmbc".to_string(),
        };
        assert!(generate_sheets(&result, &opts).is_err());
    }

    #[test]
    fn blit_respects_canvas_bounds() {
        // Canvas smaller than the blitted position must not panic.
        let mut canvas = vec![0u8; 8 * 8 * 4];
        blit(&mut canvas, 4, 8, 4, 4, 1, 0, &[0u8; 4 * 4 * 4]);
        blit(&mut canvas, 4, 8, 4, 4, 0, 2, &[0u8; 4 * 4 * 4]);
        assert_eq!(canvas.len(), 8 * 8 * 4);
    }
}
