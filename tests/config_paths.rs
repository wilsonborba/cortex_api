use cortex_api::core::config::Config;

#[test]
fn the_whisper_model_is_found_from_the_service_folder() {
    // The service unit sets WorkingDirectory to the repository root, so a
    // relative path keeps working when the checkout folder moves.
    for config in [Config::default(), Config::production()] {
        assert!(config.whisper_model_path.is_relative());
        assert!(
            config
                .whisper_model_path
                .ends_with("var/whisper-models/ggml-large-v3-turbo-q5_0.bin")
        );
    }
}
