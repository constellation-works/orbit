pub(crate) fn parallel_chunks<T: Sync, R: Send>(
    items: &[T],
    min_items: usize,
    max_threads: usize,
    work: impl Fn(&[T]) -> R + Sync,
    on_panic: impl Fn(&[T]) -> R,
) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |p| p.get())
        .min(max_threads);
    if items.len() < min_items || threads < 2 || items.is_empty() {
        return vec![work(items)];
    }
    std::thread::scope(|scope| {
        let work = &work;
        let handles = items
            .chunks(items.len().div_ceil(threads))
            .map(|chunk| {
                (
                    chunk,
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || work(chunk))
                        .ok(),
                )
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|(chunk, handle)| match handle {
                Some(handle) => handle.join().unwrap_or_else(|_| on_panic(chunk)),
                None => work(chunk),
            })
            .collect()
    })
}
