/// Redact the password portion of a database URL for safe display.
///
/// If the URL can be parsed and contains a password, replaces it with `***`.
/// If parsing fails, returns the original string unchanged.
pub(crate) fn redact_url_password(url: &str) -> String {
    toasty_core::driver::ConnectionUrl::parse(url)
        .map(|url| url.redact_password().into_owned())
        .unwrap_or_else(|_| url.to_string())
}

/// Whether prompts can be answered: the prompts are drawn on stderr and
/// answered on stdin, so both must be a terminal.
pub(crate) fn is_interactive() -> bool {
    use std::io::IsTerminal;

    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Connect to a database without any models registered; migration commands
/// only need the driver's migration tracking table.
pub(crate) async fn connect(url: &str) -> anyhow::Result<toasty::Db> {
    toasty::Db::builder().connect(url).await.map_err(|err| {
        anyhow::anyhow!("failed to connect to `{}`: {err}", redact_url_password(url))
    })
}
