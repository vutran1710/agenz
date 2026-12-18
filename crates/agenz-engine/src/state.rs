//! State writes through each field's reducer.

use std::borrow::Cow;

use agenz_model::{ErrorKind, FieldType, Program, RunError, Ty, Write};
use indexmap::IndexMap;
use serde_json::Value;

/// A field's type; a field the program does not declare keeps the latest value.
pub(crate) fn field_type<'p>(program: &'p Program, field: &str) -> Cow<'p, FieldType> {
    match program.state.get(field) {
        Some(f) => Cow::Borrowed(f),
        None => Cow::Owned(FieldType::Last { of: Ty::Json }),
    }
}

/// Apply one write through its field's reducer (append for `list of`, union for
/// `unique list of`, and so on; a list written to a list field adds each item).
pub(crate) fn apply(program: &Program, state: &mut IndexMap<String, Value>, w: &Write) -> Result<(), RunError> {
    let ft = field_type(program, &w.field);
    let cur = state.get(&w.field).cloned();
    let next = ft
        .combine(&program.types, cur, w.value.clone())
        .map_err(|e| RunError::new(ErrorKind::State, format!("cannot save to `${}`: {e}", w.field)))?;
    state.insert(w.field.clone(), next);
    Ok(())
}
