use download_manager_core::VERSION;

#[test]
fn consumer_can_read_the_linked_core_version() {
    assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
}
