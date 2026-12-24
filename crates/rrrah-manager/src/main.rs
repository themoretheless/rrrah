//! Standalone CLI wrapper around the embeddable `rrrah_manager` library.

fn main() -> anyhow::Result<()> {
    rrrah_manager::run_cli()
}
