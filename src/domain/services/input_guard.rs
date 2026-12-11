use crate::{
    core::config::Config,
    domain::{
        models::{context::ContextText, model_catalog::InputTooLarge},
        services::context,
    },
};
/// Only the accepted user text and the required workspace context enter this
/// guard. It uses the same budget and the same rendering as context assembly,
/// with no optional context, so a question it accepts always fits; retrieved
/// content is trimmed by the assembler (cortex_api#159). Thinking notes are
/// always reserved here, because the effective thinking choice comes later.
pub fn check(
    config: &Config,
    text: &str,
    workspace: Option<&ContextText>,
    context_tokens: u64,
    output_tokens: u64,
    call_tokens: u64,
) -> Result<(), InputTooLarge> {
    let available = config.answer_budget(context_tokens, output_tokens, true, call_tokens);
    if context::question_fits(config, text, workspace, available) {
        Ok(())
    } else {
        Err(InputTooLarge)
    }
}

#[cfg(test)]
mod tests {
    use super::check;
    use crate::{
        core::config::Config,
        domain::{
            models::{
                context::ContextInput, model_profile::ModelProfile, tools::answer_call_tokens,
            },
            services::context::assemble,
        },
    };

    fn largest_accepted(config: &Config, profile: ModelProfile, call_tokens: u64) -> usize {
        let accepts = |bytes: usize| {
            check(
                config,
                &"x".repeat(bytes),
                None,
                profile.context_tokens(config),
                profile.max_output_tokens(config),
                call_tokens,
            )
            .is_ok()
        };
        let (mut low, mut high) = (0usize, 64 * 1024);
        while low + 1 < high {
            let mid = low + (high - low) / 2;
            if accepts(mid) {
                low = mid;
            } else {
                high = mid;
            }
        }
        low
    }

    /// cortex_api#159: the published limit is what the guard accepts for a
    /// turn without tools, so the app check and the server agree; a short
    /// question that the prompt repeats is always inside it.
    #[test]
    fn the_published_input_limit_is_exactly_what_the_guard_accepts() {
        let config = Config::default();
        for profile in [
            ModelProfile::CortexT0,
            ModelProfile::Bonsai25Uncensored,
            ModelProfile::Bonsai25Official,
        ] {
            let published = profile.max_input_tokens(&config);
            let accepted =
                largest_accepted(&config, profile, answer_call_tokens(&config, false, false));
            assert_eq!(accepted as u64, published, "{}", profile.id());
            assert!(
                published >= 2 * config.question_repeat_max_tokens + 64,
                "{} cannot hold a repeated short question",
                profile.id()
            );
            // UTF-8 is counted by bytes, so a multibyte string obeys the same limit.
            let thai = "ก".repeat(accepted / "ก".len());
            assert!(
                check(
                    &config,
                    &thai,
                    None,
                    profile.context_tokens(&config),
                    profile.max_output_tokens(&config),
                    answer_call_tokens(&config, false, false),
                )
                .is_ok()
            );
        }
    }

    /// cortex_api#159: a 1900-byte paste passed the guard of a CLI tool turn
    /// and then failed in assembly with 1201. Every question the guard accepts
    /// now assembles, with or without tools and thinking.
    #[test]
    fn every_question_the_guard_accepts_assembles_in_a_tool_turn() {
        let config = Config::default();
        for profile in [ModelProfile::CortexT0, ModelProfile::Bonsai25Uncensored] {
            for (tools, decisions) in [(false, false), (true, false), (true, true)] {
                let call_tokens = answer_call_tokens(&config, tools, decisions);
                let largest = largest_accepted(&config, profile, call_tokens);
                for thinking in [false, true] {
                    let assembled = assemble(
                        &config,
                        ContextInput {
                            context_tokens: Some(profile.context_tokens(&config)),
                            output_tokens: Some(profile.max_output_tokens(&config)),
                            question: "x".repeat(largest),
                            thinking,
                            call_tokens,
                            ..ContextInput::default()
                        },
                    );
                    assert!(
                        assembled.is_ok(),
                        "{} tools={tools} thinking={thinking}: {largest} bytes",
                        profile.id()
                    );
                }
            }
        }
    }

    /// cortex_api#159, reproduced live: a 46-line log paste (3460 bytes) got
    /// 1201 on Bonsai, and a CLI tool turn already failed at 1900 bytes.
    #[test]
    fn a_46_line_paste_fits_a_bonsai_cli_tool_turn_with_thinking() {
        let config = Config::default();
        let profile = ModelProfile::Bonsai25Uncensored;
        let paste = format!(
            "Summarize this log in two sentences:\n{}",
            (0..46)
                .map(|i| format!(
                    "2026-12-09 10:{i:02}:07 INFO worker[{}] job {i} finished in 512 ms, rows=4096",
                    1000 + i
                ))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(paste.len() > 3400, "{}", paste.len());
        let call_tokens = answer_call_tokens(&config, true, true);
        assert!(
            check(
                &config,
                &paste,
                None,
                profile.context_tokens(&config),
                profile.max_output_tokens(&config),
                call_tokens,
            )
            .is_ok()
        );
        let assembled = assemble(
            &config,
            ContextInput {
                context_tokens: Some(profile.context_tokens(&config)),
                output_tokens: Some(profile.max_output_tokens(&config)),
                question: paste.clone(),
                thinking: true,
                call_tokens,
                ..ContextInput::default()
            },
        )
        .unwrap();
        assert_eq!(
            assembled.prompt.matches(&paste).count(),
            1,
            "a long paste is sent once"
        );
    }

    #[test]
    fn calibrated_bonsai_accepts_24kb_paste_with_tools() {
        let base = Config::default();
        let profile = ModelProfile::Bonsai25Uncensored;
        let calibrated = profile.calibrated_config(&base);
        let call_tokens = answer_call_tokens(&calibrated, true, true);
        let paste_24kb = "x".repeat(24_726);
        assert!(
            check(
                &calibrated,
                &paste_24kb,
                None,
                profile.context_tokens(&calibrated),
                profile.max_output_tokens(&calibrated),
                call_tokens,
            )
            .is_ok()
        );
        let oversized = "x".repeat(48_000);
        assert!(
            check(
                &calibrated,
                &oversized,
                None,
                profile.context_tokens(&calibrated),
                profile.max_output_tokens(&calibrated),
                call_tokens,
            )
            .is_err()
        );
    }
}
