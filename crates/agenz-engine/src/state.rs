//! Typed state: initial values and writes through reducers.

use agenz_model::{ErrorKind, FieldType, Program, RunError, Write};
use indexmap::IndexMap;
use serde_json::Value;

/// Initial state: fields with an identity start at it; others start unset.
pub(crate) fn initial(program: &Program) -> IndexMap<String, Value> {
    program.state.iter().filter_map(|(k, f)| f.identity().map(|v| (k.clone(), v))).collect()
}

/// Apply one write through its field's reducer.
pub(crate) fn apply(program: &Program, state: &mut IndexMap<String, Value>, w: &Write) -> Result<(), RunError> {
    let Some(ft) = program.state.get(&w.field) else {
        return Err(RunError::new(ErrorKind::State, format!("no state field `{}`", w.field)));
    };
    let cur = state.get(&w.field).cloned();
    let next = combine(program, ft, cur, w.value.clone())
        .map_err(|e| RunError::new(ErrorKind::State, format!("cannot write to `${}`: {e}", w.field)))?;
    state.insert(w.field.clone(), next);
    Ok(())
}

fn combine(program: &Program, ft: &FieldType, cur: Option<Value>, v: Value) -> Result<Value, agenz_model::TypeErr> {
    ft.combine(&program.types, cur, v)
}

/// Check a write without applying it (for buffered branch writes).
pub(crate) fn check(program: &Program, state: &IndexMap<String, Value>, w: &Write) -> Result<(), RunError> {
    let mut copy = IndexMap::new();
    if let Some(v) = state.get(&w.field) {
        copy.insert(w.field.clone(), v.clone());
    }
    apply(program, &mut copy, w)
}
