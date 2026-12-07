fn main() {
    // only the thin binary target depends on the build's Git identity.
    team_machine::entrypoint(option_env!("TM_BUILD_IDENTITY"));
}
