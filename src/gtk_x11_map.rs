//! One deferred installation; mapped without an optional claim still installs.
pub(super) fn take_mapped<T, C>(
    pending: &mut Option<T>,
    mapped: Option<Option<C>>,
) -> Option<(T, Option<C>)> {
    let claim = mapped?;
    Some((pending.take()?, claim))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mapping_consumes_exactly_one_installation() {
        let mut pending = Some(7);
        assert_eq!(take_mapped::<_, u32>(&mut pending, None), None);
        assert_eq!(
            take_mapped(&mut pending, Some(Some(41))),
            Some((7, Some(41)))
        );
        assert_eq!(take_mapped::<_, u32>(&mut pending, None), None);
        assert_eq!(take_mapped(&mut pending, Some(Some(99))), None);
    }
    #[test]
    fn mapped_without_claim_installs_the_ordinary_host_once() {
        let mut pending = Some(7);
        assert_eq!(
            take_mapped::<_, u32>(&mut pending, Some(None)),
            Some((7, None))
        );
        assert_eq!(take_mapped(&mut pending, Some(Some(99))), None);
    }
}
