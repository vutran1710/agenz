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

/// Keep a write's `_meta` beside its value: a field that keeps the latest value keeps
/// the latest `_meta`; any other reducer keeps the lowest confidence of its writes, with
/// the extra fields of the last.
pub(crate) fn apply_meta(program: &Program, metas: &mut IndexMap<String, agenz_model::Meta>, w: &Write) {
    let new = w.meta.clone().unwrap_or_default();
    let keeps_latest = matches!(field_type(program, &w.field).as_ref(), FieldType::Last { .. });
    let merged = match metas.get(&w.field) {
        Some(old) if !keeps_latest => {
            agenz_model::Meta { confidence: old.confidence.min(new.confidence), extra: new.extra }
        }
        _ => new,
    };
    metas.insert(w.field.clone(), merged);
}
