/// Check the entire update before committing any entry. Callers must keep the
/// backing state stable between the two passes, replay the same items when
/// cloning the iterator, and provide an infallible commit.
pub(super) fn validate_then_update<T, E>(
    updates: impl Iterator<Item = T> + Clone,
    mut validate: impl FnMut(T) -> Result<(), E>,
    mut update: impl FnMut(T),
) -> Result<(), E> {
    for entry in updates.clone() {
        validate(entry)?;
    }
    for entry in updates {
        update(entry);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_then_update;

    #[test]
    fn failure_at_any_index_keeps_every_permission() {
        for missing in 0..4 {
            let mut permissions = [false; 4];
            let result = validate_then_update(
                0..permissions.len(),
                |page| if page == missing { Err(page) } else { Ok(()) },
                |page| permissions[page] = true,
            );
            assert_eq!(result, Err(missing));
            assert_eq!(permissions, [false; 4]);
        }
    }

    #[test]
    fn all_valid_pages_commit() {
        let mut permissions = [false; 4];
        let result = validate_then_update(
            0..permissions.len(),
            |_| Ok::<(), ()>(()),
            |page| permissions[page] = true,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(permissions, [true; 4]);
    }
}
