// Conversions from Rust data to Slint values.

use slint::{Model, ModelRc, VecModel};

/// Keep repeater instances (hover, keyboard focus, selection) across repaints.
pub fn sync_model<T: Clone + PartialEq + 'static>(current: ModelRc<T>, rows: Vec<T>) -> ModelRc<T> {
    if let Some(model) = current.as_any().downcast_ref::<VecModel<T>>() {
        for (index, row) in rows.iter().enumerate().take(model.row_count()) {
            if model.row_data(index).as_ref() != Some(row) { model.set_row_data(index, row.clone()); }
        }
        while model.row_count() > rows.len() { model.remove(model.row_count() - 1); }
        for row in rows.into_iter().skip(model.row_count()) { model.push(row); }
        current
    } else { model(rows) }
}

/// Preserve pressed controls for data-only changes. Never repurpose a pressed
/// repeater at an index for a different operation or a different target.
pub fn sync_control_rows<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>, rows: Vec<T>, same_control: impl Fn(&T, &T) -> bool,
) -> ModelRc<T> {
    if current.row_count() == rows.len() && rows.iter().enumerate().all(|(index, row)| {
        current.row_data(index).is_some_and(|old|same_control(&old,row))
    }) {
        sync_model(current, rows)
    } else {
        model(rows)
    }
}

pub fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(slint::VecModel::from(rows))
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn repaint_retains_repeater_identity(){
        let original=model(vec![1,2]);let updated=sync_model(original.clone(),vec![1,3]);
        assert!(std::ptr::eq(original.as_any(),updated.as_any()));
        assert_eq!(updated.row_data(1),Some(3));
        let updated=sync_model(updated,vec![1,3,4]);assert_eq!(updated.row_count(),3);
        let updated=sync_model(updated,vec![1]);assert_eq!(updated.row_count(),1);
        assert!(std::ptr::eq(original.as_any(),updated.as_any()));
    }
}
