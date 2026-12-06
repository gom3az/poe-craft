pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn git_sha() -> &'static str {
    option_env!("POE_CRAFT_GIT_SHA").unwrap_or("unknown")
}

pub fn build_label() -> String {
    format!("v{} ({})", version(), git_sha())
}
