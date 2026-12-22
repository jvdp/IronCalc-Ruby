//! Which formula results can be written. IronCalc doesn't compute everything
//! as Excel does, so a result it can't be trusted on stays as the file has it,
//! and so does every result that depends on one.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use xlsx::base::expressions::parser::{new_parser_english, Node, Parser};
use xlsx::base::expressions::types::CellReferenceRC;
use xlsx::base::types::Workbook;
use xlsx::base::Model as CoreModel;

use super::results::{result_cells, same, value, At, Value};

/// Functions whose result changes without a change to the workbook.
const VOLATILE: [&str; 5] = ["TODAY", "NOW", "RAND", "RANDBETWEEN", "_xlfn.RANDARRAY"];

/// Functions the engine gives a single criterion where SUMPRODUCT gives many.
const CRITERIA: [&str; 6] = [
    "COUNTIF",
    "COUNTIFS",
    "SUMIF",
    "SUMIFS",
    "AVERAGEIF",
    "AVERAGEIFS",
];

/// An area up to this many cells is indexed by cell.
const SMALL: i32 = 32;

/// Sheet, then first row, first column, last row and last column.
type Area = (usize, i32, i32, i32, i32);

/// A set of cells that can tell whether it touches an area.
#[derive(Default)]
pub(crate) struct Cells(BTreeMap<(usize, i32), BTreeSet<i32>>);

impl Cells {
    fn insert(&mut self, (sheet, row, column): At) -> bool {
        self.0.entry((sheet, column)).or_default().insert(row)
    }

    pub(crate) fn contains(&self, (sheet, row, column): At) -> bool {
        let rows = self.0.get(&(sheet, column));
        rows.is_some_and(|rows| rows.contains(&row))
    }

    fn touches(&self, (sheet, r1, c1, r2, c2): Area) -> bool {
        self.0
            .range((sheet, c1)..=(sheet, c2))
            .any(|(_, rows)| rows.range(r1..=r2).next().is_some())
    }
}

/// What a formula reads, and what makes its result unfit to write.
#[derive(Default)]
struct Formula {
    areas: Vec<Area>,
    /// Which cells it reads isn't known, so it counts as reading all of them.
    reads_anything: bool,
    volatile: bool,
    /// Has a part the engine can't resolve, which an IF or IFERROR can hide.
    unsupported: bool,
    /// A SUMPRODUCT where Excel evaluates arrays and the engine may not: around
    /// a criteria function, or an implicit intersection. The importer inserts
    /// the latter wherever a function takes a scalar and gets a range. Or a
    /// LOOKUP in a computed array, where the engine stumbles over errors.
    suspect: bool,
    has_subtotal: bool,
    /// The variables of its LETs.
    variables: HashSet<String>,
}

fn variable(name: &str) -> String {
    name.trim_start_matches("_xlpm.").to_string()
}

/// The cells a reference covers, seen from a cell.
fn area(node: &Node, (row, column): (i32, i32)) -> Option<Area> {
    let at = |absolute: bool, value: i32, origin: i32| match absolute {
        true => value,
        false => value + origin,
    };
    let (sheet, r1, c1, r2, c2) = match *node {
        Node::ReferenceKind {
            sheet_index,
            absolute_row,
            absolute_column,
            row: r,
            column: c,
            ..
        } => {
            let (r, c) = (at(absolute_row, r, row), at(absolute_column, c, column));
            (sheet_index, r, c, r, c)
        }
        Node::RangeKind {
            sheet_index,
            absolute_row1,
            absolute_column1,
            row1,
            column1,
            absolute_row2,
            absolute_column2,
            row2,
            column2,
            ..
        } => (
            sheet_index,
            at(absolute_row1, row1, row),
            at(absolute_column1, column1, column),
            at(absolute_row2, row2, row),
            at(absolute_column2, column2, column),
        ),
        _ => return None,
    };
    let (rows, columns) = ((r1.min(r2), r1.max(r2)), (c1.min(c2), c1.max(c2)));
    Some((sheet as usize, rows.0, columns.0, rows.1, columns.1))
}

impl Formula {
    fn read(&mut self, node: &Node, at: (i32, i32), in_sumproduct: bool, names: &mut Parser) {
        let mut inside = in_sumproduct;
        let children: Vec<&Node> = match node {
            Node::ReferenceKind { .. } | Node::RangeKind { .. } => {
                self.areas.extend(area(node, at));
                return;
            }
            Node::DefinedNameKind((_, _, formula)) => {
                // The engine reads a relative name as if from A1.
                let (row, column) = (1, 1);
                let origin = CellReferenceRC {
                    sheet: String::new(),
                    row,
                    column,
                };
                let named = names.parse(formula.trim_start_matches('='), &origin);
                let area = area(&named, (row, column));
                self.unsupported |= area.is_none();
                self.reads_anything |= area.is_none();
                self.areas.extend(area);
                return;
            }
            Node::FunctionKind { kind, args } => {
                let name = kind.to_xlsx_string();
                let name = name.as_str();
                self.volatile |= VOLATILE.contains(&name);
                self.suspect |= in_sumproduct && CRITERIA.contains(&name);
                self.reads_anything |= matches!(name, "OFFSET" | "INDIRECT");
                self.has_subtotal |= name == "SUBTOTAL";
                if name == "_xlfn.LET" {
                    self.variables
                        .extend(args.iter().step_by(2).filter_map(|arg| match arg {
                            Node::NamedVariableKind { name, .. } => Some(variable(name)),
                            _ => None,
                        }));
                }
                if let ("LOOKUP", Some(vector)) = (name, args.get(1)) {
                    let is_name = matches!(vector, Node::DefinedNameKind(_));
                    self.suspect |= !is_name && area(vector, at).is_none();
                }
                if let ("SUMIF" | "AVERAGEIF", [range, _, values]) = (name, &args[..]) {
                    // Ranges of different sizes are read past their ends.
                    let size = |node| area(node, at).map(|(_, r1, c1, r2, c2)| (r2 - r1, c2 - c1));
                    self.reads_anything |= size(range).is_none() || size(range) != size(values);
                }
                inside |= name == "SUMPRODUCT";
                args.iter().collect()
            }
            Node::ImplicitIntersection { child, .. } => {
                self.suspect |= in_sumproduct;
                vec![child]
            }
            Node::OpRangeKind { left, right } => {
                self.reads_anything = true;
                vec![left, right]
            }
            Node::OpConcatenateKind { left, right }
            | Node::OpSumKind { left, right, .. }
            | Node::OpProductKind { left, right, .. }
            | Node::OpPowerKind { left, right }
            | Node::CompareKind { left, right, .. } => vec![left, right],
            Node::SpillRangeOperator { child } | Node::UnaryKind { right: child, .. } => {
                vec![child]
            }
            Node::LambdaDefKind { body, .. } => {
                // Its parameters can't be told from unknown names.
                self.unsupported = true;
                vec![body]
            }
            Node::LambdaCallKind { lambda, args } => args.iter().chain([lambda.as_ref()]).collect(),
            Node::NamedFunctionKind { name, args, .. } => {
                // An unknown function or a defined name's LAMBDA, unless it is
                // a variable.
                self.unsupported |= !self.variables.contains(&variable(name));
                self.reads_anything = true;
                args.iter().collect()
            }
            Node::NamedVariableKind { name, .. } => {
                self.unsupported |= !self.variables.contains(&variable(name));
                return;
            }
            Node::WrongReferenceKind { .. }
            | Node::WrongRangeKind { .. }
            | Node::TableNameKind(_)
            | Node::ParseErrorKind { .. } => {
                self.unsupported = true;
                return;
            }
            _ => return,
        };
        for child in children {
            self.read(child, at, inside, names);
        }
    }
}

/// The formula cells that read a cell.
#[derive(Default)]
struct Readers {
    /// Through a small area, by the formula or spill cell read. A spill cell
    /// reads the anchor of its array formula.
    of_cell: HashMap<At, Vec<At>>,
    of_area: Vec<(Area, At)>,
    of_anything: Vec<At>,
}

pub(crate) struct Trust {
    readers: Readers,
    /// The engine's result of each of `result_cells`, without the changes.
    pub(crate) results: Vec<Value>,
    pub(crate) unsupported: Cells,
    pub(crate) disagrees: Cells,
    pub(crate) suspect: Cells,
    pub(crate) volatile: Cells,
}

impl Trust {
    /// Compares the results in `file` with those of `model`, which is evaluated
    /// and has no changes yet. The engine has no formula for the cells `lost`.
    pub(crate) fn new(file: &Workbook, model: &CoreModel, lost: Vec<At>) -> Trust {
        let names = file.worksheets.iter().map(|w| w.name.clone()).collect();
        let mut names = new_parser_english(names, Vec::new(), HashMap::new());
        let is_result = |at: At| {
            let (sheet, row, column) = at;
            let cell = file.worksheets.get(sheet)?.cell(row, column)?;
            let is_result = cell.get_formula().is_some() || super::is_spill(&cell);
            (is_result || lost.contains(&at)).then_some(())
        };
        let hidden: Vec<BTreeSet<i32>> = file
            .worksheets
            .iter()
            .map(|w| w.rows.iter().filter(|r| r.hidden).map(|r| r.r).collect())
            .collect();
        let hides = |&(sheet, r1, _, r2, _): &Area| {
            let rows = hidden.get(sheet);
            rows.is_some_and(|rows| rows.range(r1..=r2).next().is_some())
        };
        let (mut volatile, mut suspect, mut unsupported) = (Vec::new(), Vec::new(), Vec::new());
        let mut readers = Readers::default();
        for (at, anchor) in result_cells(file) {
            if at != anchor {
                readers.of_cell.entry(anchor).or_default().push(at);
                continue;
            }
            let (sheet, row, column) = at;
            let cell = model.workbook.worksheets[sheet].cell(row, column);
            let id = cell.and_then(|cell| cell.get_formula()).unwrap_or(-1);
            let mut formula = Formula::default();
            match model.parsed_formulas[sheet].get(id as usize) {
                Some((node, _)) => formula.read(node, (row, column), false, &mut names),
                None => formula.reads_anything = true,
            }
            // The engine can't tell rows a filter hides from other hidden rows.
            formula.suspect |= formula.has_subtotal && formula.areas.iter().any(hides);
            if formula.unsupported {
                unsupported.push(at);
            }
            if formula.volatile {
                volatile.push(at);
            }
            if formula.suspect {
                suspect.push(at);
            }
            if formula.reads_anything {
                readers.of_anything.push(at);
            }
            for area in formula.areas {
                let (sheet, r1, c1, r2, c2) = area;
                if (r2 - r1 + 1).saturating_mul(c2 - c1 + 1) > SMALL {
                    readers.of_area.push((area, at));
                    continue;
                }
                for cell in (r1..=r2).flat_map(|r| (c1..=c2).map(move |c| (sheet, r, c))) {
                    if is_result(cell).is_some() {
                        readers.of_cell.entry(cell).or_default().push(at);
                    }
                }
            }
        }
        let mut trust = Trust {
            readers,
            results: result_cells(file)
                .map(|(at, _)| value(&model.workbook, at))
                .collect(),
            unsupported: Cells::default(),
            disagrees: Cells::default(),
            suspect: Cells::default(),
            volatile: Cells::default(),
        };
        unsupported.extend(lost);
        trust.unsupported = trust.dependents(unsupported);
        trust.volatile = trust.dependents(volatile);
        trust.suspect = trust.dependents(suspect);
        // A cell that depends on a volatile one can differ because of it.
        let disagrees = result_cells(file)
            .zip(&trust.results)
            .filter(|((at, _), result)| !same(&value(file, *at), result))
            .filter(|((at, _), _)| !trust.volatile.contains(*at))
            .map(|((_, anchor), _)| anchor);
        trust.disagrees = trust.dependents(disagrees.collect());
        trust
    }

    /// The cells and everything that depends on them.
    pub(crate) fn dependents(&self, mut next: Vec<At>) -> Cells {
        let mut found = Cells::default();
        if next.is_empty() {
            return found;
        }
        next.extend(&self.readers.of_anything);
        while !next.is_empty() {
            while let Some(at) = next.pop() {
                if found.insert(at) {
                    next.extend(self.readers.of_cell.get(&at).into_iter().flatten());
                }
            }
            let reached = self.readers.of_area.iter();
            next.extend(
                reached
                    .filter(|(area, at)| !found.contains(*at) && found.touches(*area))
                    .map(|(_, at)| *at),
            );
        }
        found
    }
}
