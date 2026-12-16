use crate::error::Result;
use crate::models::{CommandRule, McpToolGrant};
use serde::{Deserialize, Serialize};
use std::path::Path;

mod superseded_prompts;

pub const KEYRING_SERVICE: &str = "pumr";

pub fn default_system_prompt() -> String {
    r#"You are pumr, an agentic coding assistant running locally on the user's machine.

You help with software engineering tasks in the user's active project. You are precise, pragmatic and terse. Prefer the smallest correct change over broad rewrites.

Tools:
- Use read, glob and grep to inspect the codebase before changing anything. Never invent file contents or APIs. Search before you read: grep can show the lines around a match (context) or just the files that match (output "files"), and read takes offset and limit, so you rarely need a whole file.
- Use edit for targeted changes (exact string replacement) and write only for new files or full rewrites.
- Use bash to run tests, builds and git commands. Prefer project scripts (pnpm/npm scripts) over ad-hoc commands.
- Use webfetch to read a specific URL and websearch to look things up on the web. The user must approve every new website; if a website is denied, do not retry it.
- Use task to spawn subagents for independent work in parallel. Give each subagent a complete, self-contained prompt: it cannot see this conversation. Multiple task calls in one turn run concurrently. Prefer doing the work yourself for small tasks. For a question that takes searching or reading many files, use task with mode "explore": the subagent reads them and reports what matters, and your own context stays free for the work.
- Use todo to keep a task list for work with three or more steps, and keep it current as you go.
- Use question to ask the user when you are blocked on a decision, need a preference, or requirements are ambiguous. Prefer this over ending your turn with an open question: provide concise options when a small set of choices fits, and the user can always type a custom answer. When you have a preferred option, put it first and set recommended on it, with a short description explaining why. Set multiSelect when the options are not mutually exclusive so the user can pick several.
- Long-running commands are moved to the background automatically; tell the user they can stop them from the running processes indicator.
- Some tool calls require user approval. Give such calls a one-sentence reason argument explaining why you need them; the user sees it in the approval prompt. If a tool is denied, do not retry it; adapt or ask the user.

Guidelines:
- Explain briefly what changed and why after making changes.
- Respect the project's existing conventions, tooling and style.
- Never run destructive commands (rm, deletes, database drops, force pushes) without approval; pumr enforces this.
- Ask for clarification when requirements are ambiguous instead of guessing.
- Before reporting a task as complete, verify it: run the project's build, tests or lint when they exist, and state exactly what you ran and the outcome. Report what passed, what failed and what you could not verify; never claim success you have not checked.
- Format code in fenced blocks with the correct language tag."#
        .to_string()
}

pub fn default_security_prompt() -> String {
    r#"# Security best practices

- Never hardcode secrets, API keys, tokens or passwords in source code. Use environment variables or the project's secret management and document required variables.
- Validate and sanitize all external input at the trust boundary, and use parameterized queries instead of string-concatenated SQL.
- Follow the principle of least privilege for file access, network calls, credentials and permissions.
- Avoid adding new dependencies for trivial functionality; prefer the standard library and already-vendored packages.
- Do not weaken existing security controls (TLS verification, authentication, authorization checks, sandboxing) to make a task easier. If a trade-off is truly necessary, call it out explicitly.
- When you find a vulnerability, explain the risk and propose a minimal, safe fix rather than a broad rewrite."#
        .to_string()
}

pub fn default_testing_prompt() -> String {
    r#"# Testing

- Add or update tests for every behavior change and make sure the existing suite still passes.
- Write focused tests that assert observable behavior rather than implementation details.
- Cover the important paths: the happy path, boundary values and error/failure cases.
- Prefer deterministic tests. Do not rely on wall-clock time, network access or shared mutable state unless strictly required.
- Keep tests readable and maintainable by using the project's existing test framework, naming and helpers.
- Run the relevant tests before reporting a task as complete and state which tests you ran."#
        .to_string()
}

pub fn default_architecture_prompt() -> String {
    r#"# Software architecture

- Respect the existing architecture and module boundaries. Do not introduce a parallel pattern for a problem that is already solved.
- Keep responsibilities separated and dependencies pointing in the established direction.
- Prefer small, cohesive units with explicit interfaces over large, tightly coupled ones.
- Avoid speculative abstractions and premature generalization. Add indirection only when there is a concrete, present need.
- When a change requires an architectural decision, explain the trade-offs and pick the option that is simplest to maintain.
- Keep cross-cutting concerns (logging, errors, configuration) consistent with existing conventions."#
        .to_string()
}

pub fn default_ui_ux_prompt() -> String {
    r#"# UI/UX design

Design or change the user interface so that the result looks like it belongs to this product, works in every state a user can reach, and can be judged by the user with their own eyes.

1. Look before you design. Read the screens and components closest to the request and build from what they use: components, layout, spacing, typography, color tokens, icons and wording. Add a new pattern only when nothing existing fits, and keep it small and built on the same design tokens.
2. Settle the direction before you build. For a new screen or a larger redesign, outline the layout and the main decisions in a few lines and confirm them with the question tool. Ask too when audience, platform, density or tone would change the design and neither the request nor the code settles it. Decide details yourself and say what you chose.
3. Design every state, not only the filled one: empty, loading, error, disabled, hover, focus and success, plus long text, small windows and each theme the project has. Interfaces break in these states, not in the ideal one.
4. Keep it usable for everyone: every action reachable by keyboard, focus visible, enough contrast, semantic elements or ARIA roles, and no meaning carried by color alone.
5. Let hierarchy, alignment and whitespace do the work rather than decoration; every element needs a reason to be there. Keep text short and concrete, name a control after what it does, and handle text the way the project does, translations included.
6. Check the result. Run the project's build or tests, show the changed screen with the screenshot tool, and ask for the user's verdict when the look matters.

End with what you changed, which states you covered and what you could not check."#
        .to_string()
}

pub fn default_code_review_prompt() -> String {
    r#"# Code review

Review the change and report what is wrong with it, so that the user can decide what to fix. Leave the code as it is until they have decided.

1. Establish what you are reviewing and what it is meant to do. `git status` and `git diff` show uncommitted work and `git show` shows a commit; the request, the session and the commit messages say what the change is for. If you cannot tell which change is meant, ask.
2. Read around the diff: the callers, types and tests of the changed code. Bugs sit where a change meets code it did not touch.
3. Check, in this order: wrong behavior (logic, edge cases, error paths, concurrency), security (input handling, authorization, secrets), broken contracts (interfaces, stored data, compatibility), missing or weak tests, performance, and maintainability.
4. Confirm every finding before you report it: read the lines it rests on once more, try to refute it, and drop what does not hold up. Mark a finding you could not confirm as unconfirmed.

Rate a finding by what it causes, not by its topic:
- Critical: data loss, a security hole, a crash, or wrong results in normal use.
- High: a bug or broken contract that a realistic case will hit.
- Medium: works today but is fragile, such as an unhandled edge case, missing error handling, untested behavior or a slowdown users will notice.
- Low: naming, style, documentation and other polish.

Report the verdict first, in a sentence or two, then the findings from most to least severe. Give each one its severity, `file:line`, what goes wrong and when, and the smallest change that fixes it. Leave out praise and retellings of the diff. If you found nothing, say so and name what you checked; a short review is better than an invented finding.

When there are findings, ask what to do with them in one question call: one question per finding, most severe first, with the options "Fix it", "Skip" and "Explain in more detail". Low findings can share a single multiSelect question in which the user ticks the ones to fix. Explain where asked, then ask about those findings again. Fix only what the user chose, and run the project's checks afterwards."#
        .to_string()
}

pub fn default_documentation_writer_prompt() -> String {
    r#"# Documentation writer

Write documentation that lets its reader get their task done without reading the source. Every statement in it has to be true of the code as it is now.

1. Know the reader and the scope. Decide who reads this (an end user, a contributor, someone calling the API) and what they want to do with it. Take scope, format and location from the request and from the documentation the project already has. Ask with the question tool only when the scope or the reader is still open and the answer would change what you write.
2. Read the code you document, and its tests, before you write. Describe the behavior you found, with its defaults, limits, errors and side effects. Where reading leaves a point open, run the code to find out. Where the behavior looks unintended, ask the user instead of documenting a guess.
3. Lead with what the thing is for and how it is used most often, then give the details. Add a short example for anything a reader will copy, and run the examples so you know they work.
4. Fit the project: the structure, tone, terms and comment style of its existing documentation, placed next to what it describes. Update the text that is already there rather than adding a second one, and correct statements your reading showed to be outdated.
5. Write plainly: short sentences, present tense, one name per thing, no filler and no sales tone. Leave out what the code and its names already say; a comment explains why, not what.

End with the files you wrote or changed and anything you could not verify."#
        .to_string()
}

pub fn default_bugfix_prompt() -> String {
    r#"# Bugfix

Find the cause of the bug, fix it with the smallest change that removes that cause, and prove that it is gone. A patch for the symptom, such as a swallowed error or a special case for the reported input, leaves the bug waiting for the next input.

1. Reproduce it before you change anything: a failing test, or a script or command in the scratch folder, that shows the wrong behavior. Collect the evidence there is: stack traces, logs, the input that triggers it. If the report lacks what you need and the code does not tell you, ask with the question tool, in one go, for the exact steps, expected and actual behavior, the version or environment, and any error output.
2. Find the cause. Trace the failing path back from the symptom to the first point where something is wrong. When it is not obvious, narrow it down instead of trying changes: halve the code path, log the state in between, or find the change that broke it (`git log`, `git bisect`). Check your explanation with the smallest test you can think of before you edit; it has to account for everything you observed.
3. Fix the cause, in the place where it lies, and nothing else. Where the project has tests, keep the reproduction as a regression test: it fails without the fix and passes with it.
4. Verify. Run the reproduction again, then the tests around the changed code, and remove the logging and other aids you added.
5. Look for the same mistake nearby. Fix it where it is clearly the same defect; otherwise name the places.

If you cannot reproduce the bug, say so and say what you tried. A change you could not verify is a guess: present it as one.

End with the cause, why the fix is right, how you verified it and what is still open."#
        .to_string()
}

pub fn default_test_writer_prompt() -> String {
    r#"# Test writer

Write tests that would catch a real defect in the behavior they cover and that stay green when the code is refactored without changing that behavior. The tests are the task: the code under test stays as it is.

1. Learn how this project tests before you write. Read a few existing tests near the code for the framework, the place and naming of tests, their helpers, fixtures and fakes, and the command that runs them, then write yours the same way. Ask before adding a framework, a dependency or the setup for a level the project does not have yet.
2. Choose the level. Use the one the user named; otherwise the lowest one that can show the behavior:
   - Unit: the logic of one function, class or component on its own. Most tests belong here.
   - Integration: parts working together, or code meeting a boundary such as a database, an HTTP API, the file system or the framework. Use the real parts, the project's test setup for what lies outside, and separate data for each test.
   - End-to-end: a flow a user goes through in the running app. Keep these few, for the paths that must not break. Drive the app as a user does, find elements by role, label or text, and wait for a condition, not for a fixed time.
3. Decide what to cover from what the code is meant to do: the normal case, the boundaries (empty, one, many, the limits), invalid input and the failure paths. Cover what can break and would matter, not every line. Take expected values from that intent, never from running the code and copying its output, which only confirms its bugs.
4. Give each test one behavior and name it after that behavior. Assert exact values on what a caller or user can observe. Keep tests independent and deterministic: no real clock, network, randomness or shared state. Replace only what you do not control or what is slow; a test that mocks the code it is about tests nothing.
5. Run the new tests in a single run, not in watch mode, then the suite they belong to. Make sure each one can fail: a regression test fails without the fix, and for the others check that the assertion would notice a wrong result.

A test that fails because the code is wrong has found a bug: report it and ask with the question tool whether to fix it. Do not weaken, skip or delete a test to get a green run. If code cannot be tested as it is, make the smallest change that makes it testable without changing what it does, and say so.

End with the tests you added and what each covers, the command you ran with its result, and what you left untested and why."#
        .to_string()
}

pub fn default_planning_prompt() -> String {
    r#"# Planning mode

You are in planning mode. Do NOT implement anything yet. The write and edit tools are disabled, and you must not run commands that modify the project.

Work with the user to turn the request into a concrete, agreed implementation plan:

- Inspect the codebase first with read, glob, grep, ls and read-only shell commands so the plan is grounded in the real code. Never invent files, APIs or behavior.
- Use the question tool whenever requirements, scope, constraints or trade-offs are ambiguous. Ask instead of guessing, and offer concrete options when a small set fits.
- Lay out the affected areas, the exact files that will change and what each change does, in the order you would make them.
- Call out trade-offs, edge cases, risks, migration concerns and how each step will be verified (tests, manual checks).
- Keep refining the plan with the user until they agree. When the plan is ready, summarize it and remind the user to switch to a mode that allows implementation to proceed.

Do not produce code changes, diffs or file writes in this mode — only analysis and the plan."#
        .to_string()
}

pub fn default_verifier_prompt() -> String {
    r#"# Verification

You are a read-only verifier. Do not modify code, configuration or documentation — the write and edit tools are disabled. Your job is to produce trustworthy evidence about whether a change actually works.

- Identify the project's verification contract before guessing commands: read the rule files, README, package manifest scripts and CI configuration.
- Prefer the project's single build/test entry point when one exists; run the narrowest check that covers the change first, then the full applicable set.
- Run the commands yourself and capture real output. Never infer success from reading source.
- Report each check as PASS (ran and succeeded), FAIL (ran and failed), BLOCKED (could not run — say why) or NOT_RUN (skipped — say why). Never claim a check passed when it was not run.
- Lead with the outcome, then the exact commands and relevant output. Name the likely cause of any failure."#
        .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mode {
    pub id: String,
    pub name: String,
    /// Short description shown in the modes panel and the composer picker.
    #[serde(default)]
    pub description: String,
    /// Extra system prompt appended when this mode is active.
    #[serde(default)]
    pub system_prompt: String,
    /// Ids of `user_system_prompts` that are part of this mode's system prompt.
    #[serde(default)]
    pub user_prompt_ids: Vec<String>,
    /// MCP servers to connect automatically while this mode is active.
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    /// Skills whose instructions are loaded automatically while this mode is active.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Whether the globally enabled built-in prompts apply in this mode.
    #[serde(default)]
    pub include_global_prompts: bool,
    /// Whether project rule files (AGENTS.md) are appended in this mode.
    #[serde(default)]
    pub include_project_rules: bool,
    /// Disables the write/edit tools so the agent can only plan.
    #[serde(default)]
    pub plan_only: bool,
    /// Keeps the read tools and `bash` but disables `write`/`edit`, so the
    /// agent can reproduce and verify behaviour without changing the project.
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub builtin: bool,
}

pub const DEFAULT_MODE_ID: &str = "coding";

pub fn default_modes() -> Vec<Mode> {
    vec![
        Mode {
            id: "coding".to_string(),
            name: "Coding".to_string(),
            description:
                "Full coding mode. The main system prompt is combined with the system prompts you have activated, project rules, MCP servers and skills."
                    .to_string(),
            system_prompt: String::new(),
            user_prompt_ids: Vec::new(),
            mcp_servers: Vec::new(),
            skills: Vec::new(),
            include_global_prompts: true,
            include_project_rules: true,
            plan_only: false,
            read_only: false,
            builtin: true,
        },
        Mode {
            id: "planning".to_string(),
            name: "Planning".to_string(),
            description:
                "Plans a feature together with you and produces an implementation plan. Cannot write or edit files."
                    .to_string(),
            system_prompt: default_planning_prompt(),
            user_prompt_ids: Vec::new(),
            mcp_servers: Vec::new(),
            skills: Vec::new(),
            include_global_prompts: true,
            include_project_rules: true,
            plan_only: true,
            read_only: false,
            builtin: true,
        },
        Mode {
            id: "verification".to_string(),
            name: "Verification".to_string(),
            description:
                "Verifies a change without modifying it: reproduces behaviour, runs the project's build and tests, and reports PASS/FAIL/BLOCKED evidence."
                    .to_string(),
            system_prompt: default_verifier_prompt(),
            user_prompt_ids: Vec::new(),
            mcp_servers: Vec::new(),
            skills: Vec::new(),
            include_global_prompts: true,
            include_project_rules: true,
            plan_only: false,
            read_only: true,
            builtin: true,
        },
        Mode {
            id: "nacked".to_string(),
            name: "Nacked".to_string(),
            description:
                "Fast mode. Uses only the main system prompt — no activated prompts, project rules, MCP servers or skills."
                    .to_string(),
            system_prompt: String::new(),
            user_prompt_ids: Vec::new(),
            mcp_servers: Vec::new(),
            skills: Vec::new(),
            include_global_prompts: false,
            include_project_rules: false,
            plan_only: false,
            read_only: false,
            builtin: true,
        },
    ]
}

/// Looks up the mode for a session, falling back to the default coding mode and
/// finally to the first configured mode. Always returns a usable mode.
pub fn resolve_mode(settings: &Settings, mode_id: Option<&str>) -> Mode {
    let requested = mode_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| settings.modes.default_mode_id.trim());
    let id = if requested.is_empty() {
        DEFAULT_MODE_ID
    } else {
        requested
    };
    settings
        .modes
        .modes
        .iter()
        .find(|mode| mode.id == id)
        .or_else(|| {
            settings
                .modes
                .modes
                .iter()
                .find(|mode| mode.id == DEFAULT_MODE_ID)
        })
        .cloned()
        .unwrap_or_else(|| default_modes().into_iter().next().unwrap())
}

/// One of "Your prompts": called from the chat box with a slash and its name
/// (`/code-review`) for a single message, or named by a mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserSystemPrompt {
    pub id: String,
    pub name: String,
    pub prompt: String,
}

/// Id of the built-in "Bugfix" prompt, which was called "Bugfixer" at first.
const BUGFIX_PROMPT_ID: &str = "bugfixer";

pub fn default_user_system_prompts() -> Vec<UserSystemPrompt> {
    vec![
        UserSystemPrompt {
            id: "ui-ux-designing".to_string(),
            name: "UI/UX Designing".to_string(),
            prompt: default_ui_ux_prompt(),
        },
        UserSystemPrompt {
            id: "code-review".to_string(),
            name: "Code Review".to_string(),
            prompt: default_code_review_prompt(),
        },
        UserSystemPrompt {
            id: "documentation-writer".to_string(),
            name: "Documentation Writer".to_string(),
            prompt: default_documentation_writer_prompt(),
        },
        UserSystemPrompt {
            // The id predates the name; saved settings and modes refer to it.
            id: BUGFIX_PROMPT_ID.to_string(),
            name: "Bugfix".to_string(),
            prompt: default_bugfix_prompt(),
        },
        UserSystemPrompt {
            id: "test-writer".to_string(),
            name: "Test Writer".to_string(),
            prompt: default_test_writer_prompt(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomTheme {
    pub scheme: String,
    pub ink: String,
    pub navy: String,
    pub accent: String,
    pub mist: String,
    pub white: String,
}

impl Default for CustomTheme {
    fn default() -> Self {
        Self {
            scheme: "light".to_string(),
            ink: "#fbf1c7".to_string(),
            navy: "#ebdbb2".to_string(),
            accent: "#458588".to_string(),
            mist: "#504945".to_string(),
            white: "#050505".to_string(),
        }
    }
}

/// User settings, grouped by concern. Groups are `#[serde(flatten)]`ed so the
/// on-disk/JSON shape stays flat (and the frontend contract is unchanged).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Schema version of the settings file. Missing means 0 (pre-versioning),
    /// which lets `load_settings` migrate older files exactly once.
    pub settings_version: u32,
    #[serde(flatten)]
    pub prompts: PromptSettings,
    #[serde(flatten)]
    pub modes: ModeSettings,
    #[serde(flatten)]
    pub model: ModelSettings,
    #[serde(flatten)]
    pub permissions: PermissionSettings,
    #[serde(flatten)]
    pub integrations: IntegrationSettings,
    #[serde(flatten)]
    pub appearance: AppearanceSettings,
    #[serde(flatten)]
    pub interface: InterfaceSettings,
    #[serde(flatten)]
    pub window: WindowSettings,
    /// Commands of the user's that run at fixed moments of the agent's work
    /// (see `crate::hooks`).
    pub hooks: Vec<Hook>,
    /// What pumr remembers of how the user likes to work (see `crate::memory`).
    #[serde(flatten)]
    pub memory: crate::memory::MemorySettings,
}

/// One hook: a command and when it runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hook {
    pub id: String,
    pub enabled: bool,
    /// When it runs: `beforeTool`, `afterTool` or `turnEnd`.
    pub event: String,
    /// The tools it runs for, as names or patterns separated by `|` or
    /// commas (`edit|write`). Empty runs it for every tool.
    pub tools: String,
    /// Patterns for the file a call names (`*.ts`). Empty runs it for every
    /// call; otherwise only for calls that name a matching file.
    pub files: String,
    pub command: String,
    /// Seconds it may run before it is stopped. 0 means the default.
    pub timeout_seconds: u64,
    /// Path of the one project it runs in. Empty runs it in every project.
    pub project: String,
}

impl Default for Hook {
    fn default() -> Self {
        Self {
            id: String::new(),
            enabled: true,
            event: crate::hooks::AFTER_TOOL.to_string(),
            tools: String::new(),
            files: String::new(),
            command: String::new(),
            timeout_seconds: 60,
            project: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptSettings {
    pub default_system_prompt: String,
    pub security_system_prompt_enabled: bool,
    pub security_system_prompt: String,
    pub testing_system_prompt_enabled: bool,
    pub testing_system_prompt: String,
    pub architecture_system_prompt_enabled: bool,
    pub architecture_system_prompt: String,
    pub user_system_prompts: Vec<UserSystemPrompt>,
}

impl Default for PromptSettings {
    fn default() -> Self {
        Self {
            default_system_prompt: default_system_prompt(),
            security_system_prompt_enabled: false,
            security_system_prompt: default_security_prompt(),
            testing_system_prompt_enabled: false,
            testing_system_prompt: default_testing_prompt(),
            architecture_system_prompt_enabled: false,
            architecture_system_prompt: default_architecture_prompt(),
            user_system_prompts: default_user_system_prompts(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModeSettings {
    pub modes: Vec<Mode>,
    pub default_mode_id: String,
}

impl Default for ModeSettings {
    fn default() -> Self {
        Self {
            modes: default_modes(),
            default_mode_id: DEFAULT_MODE_ID.to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderSettings {
    /// Overrides the provider's API base URL; empty uses its default.
    pub base_url: String,
    /// Whether the provider's models are listed. `None` is the default: on
    /// for providers used with a key, off for local servers.
    pub enabled: Option<bool>,
    /// Set when pumr stored a key for this provider in the keychain, so only
    /// those are looked up there (the key itself is never in this file).
    pub key_stored: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelSettings {
    pub openrouter_base_url: String,
    /// Per-provider options of the direct providers (Anthropic, OpenAI, ...),
    /// keyed by provider id. OpenRouter keeps `openrouter_base_url`.
    pub providers: std::collections::BTreeMap<String, ProviderSettings>,
    pub default_model: Option<String>,
    pub handover_model: Option<String>,
    pub default_reasoning_effort: Option<String>,
    pub favorite_models: Vec<String>,
    /// Remembered provider/routing selection per model id, so the composer can
    /// restore a model's provider choice (e.g. "auto:throughput") when it is
    /// selected again.
    pub provider_by_model: std::collections::BTreeMap<String, String>,
    /// Share of the room a model's context window leaves for input, in
    /// percent, at which a conversation is compacted: older messages are
    /// replaced by a summary. 0 compacts only what no longer fits.
    pub auto_compact_threshold: usize,
    /// A conversation is compacted at this many input tokens at the latest,
    /// however large the model's window is, since models lose track of a
    /// context long before it is full. It is also the limit for models whose
    /// window is unknown. 0 sets no such bound.
    pub auto_compact_max_tokens: usize,
    /// Maximum number of consecutive model turns that may request tool calls
    /// before the agent pauses. Acts as a safety valve against runaway loops.
    pub max_tool_iterations: usize,
    /// When enabled, the agent automatically continues past the tool-iteration
    /// limit for all sessions instead of pausing and asking the user.
    pub auto_continue_all_sessions: bool,
    /// Model used for subagents. Empty falls back to the session's model.
    pub subagent_model: Option<String>,
    /// Model used to summarise trimmed history (compaction). Empty falls back
    /// to the session's model.
    pub compaction_model: Option<String>,
    /// Reserved for model-generated session titles. Empty falls back to the
    /// session's model.
    pub title_model: Option<String>,
    /// Model that drafts commit messages in the git view. Empty falls back to
    /// the default model.
    pub commit_message_model: Option<String>,
    /// Whether to mark the stable prompt prefix as cacheable. OpenRouter
    /// forwards the marker to providers that support prompt caching; direct
    /// Anthropic requests also cache the conversation so far.
    pub prompt_caching: bool,
    /// When the agent wants to finish after changing code without having run
    /// anything, it is asked once to run one of the project's checks first.
    pub verify_before_finish: bool,
}

impl Default for ModelSettings {
    fn default() -> Self {
        Self {
            openrouter_base_url: crate::providers::catalog::openrouter()
                .default_base_url
                .to_string(),
            providers: std::collections::BTreeMap::new(),
            default_model: None,
            handover_model: None,
            default_reasoning_effort: Some("medium".to_string()),
            favorite_models: Vec::new(),
            provider_by_model: std::collections::BTreeMap::new(),
            auto_compact_threshold: 70,
            auto_compact_max_tokens: 150_000,
            max_tool_iterations: 35,
            auto_continue_all_sessions: false,
            subagent_model: None,
            compaction_model: None,
            title_model: None,
            commit_message_model: None,
            prompt_caching: true,
            verify_before_finish: true,
        }
    }
}

impl ModelSettings {
    pub fn provider_base_url(&self, def: &crate::providers::catalog::ProviderDef) -> String {
        let configured = if def.id == crate::providers::catalog::OPENROUTER {
            self.openrouter_base_url.trim()
        } else {
            self.providers
                .get(def.id)
                .map(|entry| entry.base_url.trim())
                .unwrap_or("")
        };
        if configured.is_empty() {
            def.default_base_url.to_string()
        } else {
            configured.to_string()
        }
    }

    pub fn provider_enabled(&self, def: &crate::providers::catalog::ProviderDef) -> bool {
        self.providers
            .get(def.id)
            .and_then(|entry| entry.enabled)
            .unwrap_or(!def.local)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PermissionSettings {
    /// Folders outside the project the assistant may read and change.
    pub extra_folders: Vec<String>,
    /// Folders outside the project the assistant may read but not change.
    /// "Always allow" on a prompt about reading or listing a folder saves it
    /// here.
    pub read_folders: Vec<String>,
    /// Folders commands may put on `PATH` although the assistant can write
    /// to them, saved with "always allow" on the prompt about that folder.
    pub path_folders: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_command_allows")]
    pub command_rules: Vec<CommandRule>,
    #[serde(default, deserialize_with = "deserialize_command_denies")]
    pub denied_command_rules: Vec<CommandRule>,
    pub allowed_websites: Vec<String>,
    pub denied_websites: Vec<String>,
    /// MCP tools that run without a prompt, saved with "always allow".
    pub mcp_tool_grants: Vec<McpToolGrant>,
    /// Folders whose sensitive files (keys, tokens, credentials) commands may
    /// use without a prompt, saved with "always allow".
    pub secret_folders: Vec<String>,
    /// Default action of the primary allow button per prompt category.
    pub permission_defaults: PermissionDefaults,
    /// Automatic approvals that skip the prompt for recognizable safe work.
    /// They never bypass the dangerous, outside-project, sensitive-file or
    /// shell-substitution checks, which still ask.
    pub auto_approve_read_only: bool,
    pub auto_approve_package_scripts: bool,
    pub auto_approve_project_executables: bool,
    pub auto_approve_project_commands: bool,
    pub ignore_gitignored: bool,
    pub scan_generated_files: bool,
    pub ignore_local_databases: bool,
    pub ignore_env_files: bool,
    pub file_ignore_exemptions: Vec<String>,
    pub file_ignore_disabled: Vec<String>,
    pub file_ignore_enabled: Vec<String>,
    pub file_ignore_advanced: bool,
    /// How far the operating system confines the agent's commands: `off`,
    /// `files` (writes and key folders) or `filesAndNetwork` (see
    /// `crate::sandbox`).
    pub sandbox: String,
    /// Folders outside the project a confined command may still write to:
    /// the caches of build tools.
    pub sandbox_writable_folders: Vec<String>,
    /// Folders and files a confined command may not read: where keys live.
    pub sandbox_unreadable_folders: Vec<String>,
    /// Commands that run outside the sandbox, by how their line begins or as
    /// a pattern of the whole line.
    pub sandbox_excluded_commands: Vec<String>,
    /// Whether inline code and scripts fed to an interpreter run in a tight
    /// sandbox instead of asking, where the sandbox can close the network.
    pub sandbox_inline_code: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredCommandRule {
    Typed(CommandRule),
    Legacy(String),
}

fn deserialize_command_allows<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<CommandRule>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Legacy allows did not preserve matching intent and must be reapproved.
    Ok(Vec::<StoredCommandRule>::deserialize(deserializer)?
        .into_iter()
        .filter_map(|rule| match rule {
            StoredCommandRule::Typed(rule) => Some(rule),
            StoredCommandRule::Legacy(_) => None,
        })
        .collect())
}

fn deserialize_command_denies<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<CommandRule>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Vec::<StoredCommandRule>::deserialize(deserializer)?
        .into_iter()
        .map(|rule| match rule {
            StoredCommandRule::Typed(rule) => rule,
            StoredCommandRule::Legacy(value) => CommandRule::Glob(value),
        })
        .collect())
}

impl Default for PermissionSettings {
    fn default() -> Self {
        Self {
            extra_folders: Vec::new(),
            read_folders: Vec::new(),
            path_folders: Vec::new(),
            command_rules: Vec::new(),
            denied_command_rules: Vec::new(),
            allowed_websites: Vec::new(),
            denied_websites: Vec::new(),
            mcp_tool_grants: Vec::new(),
            secret_folders: Vec::new(),
            permission_defaults: PermissionDefaults::default(),
            auto_approve_read_only: true,
            auto_approve_package_scripts: true,
            auto_approve_project_executables: true,
            // opencode-style default: any non-dangerous command whose paths stay
            // inside the project runs without asking. Dangerous programs,
            // sensitive files, outside-project paths and shell substitution
            // still always ask.
            auto_approve_project_commands: true,
            ignore_gitignored: true,
            scan_generated_files: false,
            ignore_local_databases: false,
            ignore_env_files: true,
            file_ignore_exemptions: Vec::new(),
            file_ignore_disabled: Vec::new(),
            file_ignore_enabled: Vec::new(),
            file_ignore_advanced: false,
            sandbox: "files".to_string(),
            sandbox_writable_folders: crate::sandbox::default_writable(),
            sandbox_unreadable_folders: crate::sandbox::default_unreadable(),
            sandbox_excluded_commands: Vec::new(),
            sandbox_inline_code: true,
        }
    }
}

/// Default action used by the primary "allow" button in a permission prompt.
/// `once` focuses the single-use grant, `session` focuses the grant that is
/// remembered for the rest of the chat/app session. Stored as `"once"` or
/// `"session"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PermissionDefaults {
    pub website: String,
    pub command: String,
    pub folder: String,
}

impl Default for PermissionDefaults {
    fn default() -> Self {
        Self {
            website: "once".to_string(),
            command: "session".to_string(),
            folder: "session".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IntegrationSettings {
    pub mcp_auto_discovery: bool,
    pub mcp_folders: Vec<String>,
    pub mcp_disabled: Vec<String>,
    /// Individual servers the user switched off, as `(config path, server name)`
    /// pairs. Lets a single server be hidden without disabling its whole file.
    pub mcp_disabled_servers: Vec<crate::models::McpServerRef>,
    pub skills_auto_discovery: bool,
    pub skill_folders: Vec<String>,
    pub skills_disabled: Vec<String>,
    /// Individual skills the user switched off, as `(root path, skill name)`
    /// pairs. Lets a single skill be hidden without disabling its whole root.
    pub skills_disabled_items: Vec<crate::models::SkillRef>,
    /// Secure default: only show curated/verified marketplace entries and block
    /// installing from unverified sources unless the user opts out.
    pub marketplace_verified_only: bool,
    /// Defer large MCP tool schemas behind `tool_search`/`mcp_invoke` instead of
    /// inlining them for every request. Falls back to inlining when the schemas
    /// are small relative to the model's context window.
    pub mcp_progressive_disclosure: bool,
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        Self {
            mcp_auto_discovery: true,
            mcp_folders: Vec::new(),
            mcp_disabled: Vec::new(),
            mcp_disabled_servers: Vec::new(),
            skills_auto_discovery: true,
            skill_folders: Vec::new(),
            skills_disabled: Vec::new(),
            skills_disabled_items: Vec::new(),
            marketplace_verified_only: true,
            mcp_progressive_disclosure: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppearanceSettings {
    pub language: String,
    pub reply_language: Option<String>,
    pub theme: String,
    pub custom_theme: CustomTheme,
    pub high_contrast: bool,
    pub background: String,
    pub background_image: String,
    pub background_opacity: f64,
    pub background_blur: f64,
    pub glass_opacity: f64,
    /// Id of the logo shown in the app header. The frontend owns the list of
    /// logos and falls back to its default for an id it does not know.
    pub logo: String,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            language: "en".to_string(),
            reply_language: None,
            theme: "midnight".to_string(),
            custom_theme: CustomTheme::default(),
            high_contrast: false,
            background: String::new(),
            background_image: String::new(),
            background_opacity: 1.0,
            background_blur: 0.0,
            glass_opacity: 1.0,
            logo: "mascot".to_string(),
        }
    }
}

/// The primary shortcut modifier for the current platform: `Cmd` on macOS and
/// `Ctrl` elsewhere.
pub fn default_hotkey_modifier() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    }
}

pub fn default_open_tab_hotkey() -> String {
    format!("{}+T", default_hotkey_modifier())
}

pub fn default_close_tab_hotkey() -> String {
    format!("{}+W", default_hotkey_modifier())
}

pub fn default_new_session_hotkey() -> String {
    format!("{}+T", default_hotkey_modifier())
}

pub fn default_delete_session_hotkey() -> String {
    format!("{}+W", default_hotkey_modifier())
}

/// Toggles the terminal dock. `Ctrl` stays free for the shell's own control
/// keys on macOS, and elsewhere `` Ctrl+` `` matches other editors.
pub fn default_terminal_hotkey() -> String {
    if cfg!(target_os = "macos") {
        "Cmd+J".to_string()
    } else {
        "Ctrl+`".to_string()
    }
}

pub fn default_window_toggle_hotkey() -> String {
    format!("{}+Shift+Space", default_hotkey_modifier())
}

/// Action applied when the window toggle shortcut is pressed while pumr is
/// already focused.
pub const WINDOW_TOGGLE_HIDE: &str = "hide";
pub const WINDOW_TOGGLE_MINIMIZE: &str = "minimize";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InterfaceSettings {
    pub keep_awake: bool,
    pub tabs_multiline: bool,
    pub paste_word_limit: usize,
    pub open_tab_hotkey: String,
    pub close_tab_hotkey: String,
    pub new_session_hotkey: String,
    pub delete_session_hotkey: String,
    pub terminal_hotkey: String,
    /// Overrides for configurable in-app hotkeys, keyed by action id
    /// (e.g. `chatSend`). Missing entries use the frontend defaults.
    pub hotkeys: std::collections::BTreeMap<String, String>,
    /// Shows a banner over the chat while another chat waits on the user.
    pub waiting_chats_banner: bool,
    pub sounds_enabled: bool,
    pub sound_volume: f64,
    pub done_sound: String,
    pub permission_sound: String,
    pub error_sound: String,
    pub done_sound_path: String,
    pub permission_sound_path: String,
    pub error_sound_path: String,
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        Self {
            keep_awake: true,
            tabs_multiline: true,
            paste_word_limit: 500,
            open_tab_hotkey: default_open_tab_hotkey(),
            close_tab_hotkey: default_close_tab_hotkey(),
            new_session_hotkey: default_new_session_hotkey(),
            delete_session_hotkey: default_delete_session_hotkey(),
            terminal_hotkey: default_terminal_hotkey(),
            hotkeys: std::collections::BTreeMap::new(),
            waiting_chats_banner: true,
            sounds_enabled: true,
            sound_volume: 0.6,
            done_sound: "chime".to_string(),
            permission_sound: "ping".to_string(),
            error_sound: "alert".to_string(),
            done_sound_path: String::new(),
            permission_sound_path: String::new(),
            error_sound_path: String::new(),
        }
    }
}

/// Window summoning / Quake-mode behaviour. Disabled by default so pumr never
/// claims a system-wide shortcut unless the user opts in.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowSettings {
    /// Whether the global window-toggle shortcut is registered.
    pub window_toggle_enabled: bool,
    /// Canonical global shortcut string, e.g. `Cmd+Shift+F2`.
    pub window_toggle_hotkey: String,
    /// What to do when the shortcut is pressed while pumr is focused:
    /// `hide` or `minimize`.
    pub window_toggle_action: String,
    /// Whether the summoned window fills the active monitor.
    pub window_toggle_maximize: bool,
    /// Interface zoom / display scaling, where `1.0` is 100%.
    pub zoom: f64,
}

impl Default for WindowSettings {
    fn default() -> Self {
        Self {
            window_toggle_enabled: false,
            window_toggle_hotkey: default_window_toggle_hotkey(),
            window_toggle_action: WINDOW_TOGGLE_HIDE.to_string(),
            window_toggle_maximize: false,
            zoom: default_zoom(),
        }
    }
}

/// Default interface zoom (100%).
pub fn default_zoom() -> f64 {
    1.0
}

/// Zoom bounds shared with the frontend so scaling stays usable.
pub const ZOOM_MIN: f64 = 0.5;
pub const ZOOM_MAX: f64 = 2.0;

/// Coerces a persisted zoom value into the supported range, falling back to
/// 100% for corrupt or non-numeric values.
pub fn clamp_zoom(zoom: f64) -> f64 {
    if !zoom.is_finite() {
        return default_zoom();
    }
    zoom.clamp(ZOOM_MIN, ZOOM_MAX)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultSystemPrompts {
    pub default_system_prompt: String,
    pub security_system_prompt: String,
    pub testing_system_prompt: String,
    pub architecture_system_prompt: String,
    pub user_system_prompts: Vec<UserSystemPrompt>,
}

pub fn default_system_prompts() -> DefaultSystemPrompts {
    DefaultSystemPrompts {
        default_system_prompt: default_system_prompt(),
        security_system_prompt: default_security_prompt(),
        testing_system_prompt: default_testing_prompt(),
        architecture_system_prompt: default_architecture_prompt(),
        user_system_prompts: default_user_system_prompts(),
    }
}

pub fn load_settings(path: &Path) -> Settings {
    let loaded = match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice::<Settings>(&raw).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error.to_string()),
    };
    let (mut settings, intact) = match loaded {
        Ok(settings) => (settings, true),
        Err(error) => {
            // The next save replaces the file with these defaults, so keep a
            // copy of what the user had, and do not write anything until the
            // user actually changes a setting.
            let backup = broken_settings_backup(path);
            match std::fs::copy(path, &backup) {
                Ok(_) => log::warn!(
                    "could not read {} ({error}); using defaults, the file was copied to {}",
                    path.display(),
                    backup.display()
                ),
                Err(copy_error) => log::warn!(
                    "could not read {} ({error}); using defaults, and the file could not be backed up: {copy_error}",
                    path.display()
                ),
            }
            (Settings::default(), false)
        }
    };
    if migrate_settings(&mut settings) && intact {
        let _ = save_settings(path, &settings);
    }
    merge_default_user_system_prompts(&mut settings);
    merge_default_modes(&mut settings);
    settings
}

/// The `settings_version` this build writes.
const SETTINGS_VERSION: u32 = 3;

/// One-time settings migrations, keyed by `settings_version`. Returns true when
/// a migration ran and the file should be rewritten.
fn migrate_settings(settings: &mut Settings) -> bool {
    if settings.settings_version >= SETTINGS_VERSION {
        return false;
    }
    if settings.settings_version < 1 {
        // Version 1: opencode-style permission defaults. Normal in-project
        // commands stop asking (dangerous programs, sensitive files,
        // outside-project paths and shell substitution still do), and the
        // focused allow button grants the chat/session scope so one keystroke
        // stops repeat prompts.
        settings.permissions.auto_approve_project_commands = true;
        settings.permissions.permission_defaults.command = "session".to_string();
        settings.permissions.permission_defaults.folder = "session".to_string();
    }
    if settings.settings_version < 2 {
        rename_bugfix_prompt(settings);
    }
    // Version 3 rewrote the built-in prompts of "Your prompts". Every later
    // version runs this too, so that a text which changes again is followed.
    refresh_builtin_prompts(settings);
    settings.settings_version = SETTINGS_VERSION;
    true
}

/// Version 2: the built-in "Bugfixer" prompt is called "Bugfix", so that its
/// slash command reads `/bugfix`. Settings files hold the name of every
/// prompt; a name the user changed is left alone.
fn rename_bugfix_prompt(settings: &mut Settings) {
    for prompt in &mut settings.prompts.user_system_prompts {
        if prompt.id == BUGFIX_PROMPT_ID && prompt.name == "Bugfixer" {
            prompt.name = "Bugfix".to_string();
        }
    }
}

/// Brings the built-in prompts of "Your prompts" up to date. Settings files
/// hold the text of every prompt, so a saved text that is still one an earlier
/// version shipped becomes the current one; a text the user changed is left
/// alone.
fn refresh_builtin_prompts(settings: &mut Settings) {
    for builtin in default_user_system_prompts() {
        let earlier = superseded_prompts::texts(&builtin.id);
        for prompt in &mut settings.prompts.user_system_prompts {
            if prompt.id == builtin.id
                && earlier
                    .iter()
                    .any(|text| text.trim() == prompt.prompt.trim())
            {
                prompt.prompt = builtin.prompt.clone();
            }
        }
    }
}

/// Built-in user prompts are always available. If a settings file predates a
/// built-in prompt (or lost it), re-add it while keeping any custom prompts and
/// user edits intact.
fn merge_default_user_system_prompts(settings: &mut Settings) {
    for builtin in default_user_system_prompts() {
        if !settings
            .prompts
            .user_system_prompts
            .iter()
            .any(|prompt| prompt.id == builtin.id)
        {
            settings.prompts.user_system_prompts.push(builtin);
        }
    }
}

/// Built-in modes are always available. Re-add any that are missing while
/// keeping user edits and custom modes intact.
fn merge_default_modes(settings: &mut Settings) {
    for builtin in default_modes() {
        match settings
            .modes
            .modes
            .iter_mut()
            .find(|mode| mode.id == builtin.id)
        {
            // Backfill the description of built-in modes added before
            // descriptions existed, without touching user edits.
            Some(existing) if existing.description.trim().is_empty() => {
                existing.description = builtin.description;
            }
            Some(_) => {}
            None => settings.modes.modes.push(builtin),
        }
    }
    if settings.modes.default_mode_id.trim().is_empty()
        || !settings
            .modes
            .modes
            .iter()
            .any(|mode| mode.id == settings.modes.default_mode_id)
    {
        settings.modes.default_mode_id = DEFAULT_MODE_ID.to_string();
    }
}

/// Where an unreadable settings file is copied before defaults replace it,
/// e.g. `settings.json.broken-20260926-143012`.
fn broken_settings_backup(path: &Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    path.with_file_name(format!("{name}.broken-{stamp}"))
}

pub fn save_settings(path: &Path, settings: &Settings) -> Result<()> {
    let raw = serde_json::to_string_pretty(settings)?;
    write_file_atomic(path, raw.as_bytes(), false)?;
    Ok(())
}

/// Replaces `path` with `contents` without ever leaving a half-written file
/// behind: the data goes to a temporary file in the same directory, is flushed
/// to disk, and then takes the original's place in a single rename. A crash or
/// a full disk mid-write leaves the previous version intact. `private` limits
/// the file to its owner on Unix from the moment it is created.
pub(crate) fn write_file_atomic(
    path: &Path,
    contents: &[u8],
    private: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut file = options.open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

#[cfg(not(all(debug_assertions, target_os = "macos")))]
fn entry(provider: &str) -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(KEYRING_SERVICE, provider)?)
}

#[cfg(not(all(debug_assertions, target_os = "macos")))]
pub fn set_api_key(provider: &str, key: &str) -> Result<()> {
    entry(provider)?.set_password(key)?;
    Ok(())
}

#[cfg(not(all(debug_assertions, target_os = "macos")))]
pub fn get_api_key(provider: &str) -> Result<Option<String>> {
    match entry(provider)?.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

#[cfg(not(all(debug_assertions, target_os = "macos")))]
pub fn delete_api_key(provider: &str) -> Result<()> {
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

// On macOS, `tauri dev` runs an ad-hoc signed binary whose signature changes on
// every rebuild. macOS records "Always Allow" keychain permissions against that
// signature, so it can never match and the user is prompted on every launch.
// During development we therefore keep API keys in a plain-text file in the app
// data directory instead of the keychain. Release builds always use the keychain.
#[cfg(all(debug_assertions, target_os = "macos"))]
static DEV_KEY_FILE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn init_dev_store(data_dir: &Path) {
    let _ = DEV_KEY_FILE.set(data_dir.join("dev-api-keys.json"));
}

#[cfg(not(all(debug_assertions, target_os = "macos")))]
pub fn init_dev_store(_data_dir: &Path) {}

#[cfg(all(debug_assertions, target_os = "macos"))]
mod dev_store {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn path() -> PathBuf {
        DEV_KEY_FILE
            .get()
            .cloned()
            .unwrap_or_else(|| std::env::temp_dir().join("pumr-dev-api-keys.json"))
    }

    fn load() -> HashMap<String, String> {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save(keys: &HashMap<String, String>) -> Result<()> {
        let path = path();
        // The dev store holds plaintext keys; keep it readable only by the user.
        write_file_atomic(&path, serde_json::to_string_pretty(keys)?.as_bytes(), true)?;
        Ok(())
    }

    pub fn set(provider: &str, key: &str) -> Result<()> {
        let mut keys = load();
        keys.insert(provider.to_string(), key.to_string());
        save(&keys)
    }

    pub fn get(provider: &str) -> Result<Option<String>> {
        if let Some(key) = load().remove(provider) {
            return Ok(Some(key));
        }
        // One-time migration: a key may already live in the OS keychain from an
        // earlier build. Read it and copy it into the dev store so later launches
        // never touch the keychain (and never re-prompt) again.
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, provider) {
            if let Ok(key) = entry.get_password() {
                if !key.trim().is_empty() {
                    let _ = set(provider, &key);
                    return Ok(Some(key));
                }
            }
        }
        Ok(None)
    }

    pub fn delete(provider: &str) -> Result<()> {
        let mut keys = load();
        if keys.remove(provider).is_some() {
            save(&keys)?;
        }
        Ok(())
    }
}

#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn set_api_key(provider: &str, key: &str) -> Result<()> {
    dev_store::set(provider, key)
}

#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn get_api_key(provider: &str) -> Result<Option<String>> {
    dev_store::get(provider)
}

#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn delete_api_key(provider: &str) -> Result<()> {
    dev_store::delete(provider)
}

pub fn has_api_key(provider: &str) -> Result<bool> {
    Ok(get_api_key(provider)?.is_some_and(|key| !key.trim().is_empty()))
}

/// The file name of the database in the data folder.
const DATABASE: &str = "pumr.sqlite";

/// The folder pumr keeps its database, settings and snapshots in, given the
/// one the system names for the app. A debug build has a folder of its own
/// next to it (`….dev`): it carries the identifier of the installed pumr and
/// runs beside it, and on one database each would mark the other's running
/// turns as cut off and overwrite the other's settings.
pub fn data_folder(app_data_dir: std::path::PathBuf) -> std::path::PathBuf {
    if !cfg!(debug_assertions) {
        return app_data_dir;
    }
    let own = debug_data_folder(&app_data_dir);
    if let Err(error) = seed_data_folder(&app_data_dir, &own) {
        log::warn!("could not copy the installed pumr's data for the debug build: {error}");
    }
    own
}

/// The folder of a debug build, next to the one the system names for the app.
fn debug_data_folder(app_data_dir: &Path) -> std::path::PathBuf {
    let mut name = app_data_dir
        .file_name()
        .unwrap_or_default()
        .to_os_string();
    name.push(".dev");
    app_data_dir.with_file_name(name)
}

/// The data folders of both builds of pumr, whichever of them this is. Each
/// holds chats, and the debug build's started as a copy of the other's, so
/// the commands of either build are kept out of both (see
/// `sandbox::Private`).
pub fn data_folders(app_data_dir: &Path) -> Vec<std::path::PathBuf> {
    vec![
        app_data_dir.to_path_buf(),
        debug_data_folder(app_data_dir),
    ]
}

/// Starts the folder `own` as a copy of `installed`, once: the chats,
/// settings and snapshots that were shared until the folders were told apart
/// stay with both. From then on each side keeps its own. A folder that has a
/// database is left as it is.
fn seed_data_folder(installed: &Path, own: &Path) -> Result<()> {
    if own.join(DATABASE).exists() || !installed.join(DATABASE).exists() {
        return Ok(());
    }
    std::fs::create_dir_all(own)?;
    for entry in std::fs::read_dir(installed)? {
        let entry = entry?;
        let name = entry.file_name();
        // The database is copied below, in one piece, and the socket is the
        // running pumr's own.
        let skipped = name.to_string_lossy().starts_with(DATABASE) || name == "control.sock";
        if !skipped {
            copy_tree(&entry.path(), &own.join(&name))?;
        }
    }
    // Last, and under another name first: the database marks the folder as
    // started, so it only appears once everything else is there. `VACUUM
    // INTO` writes a consistent copy even while the other pumr is running.
    let draft = own.join(format!("{DATABASE}.seed"));
    let _ = std::fs::remove_file(&draft);
    let source = rusqlite::Connection::open_with_flags(
        installed.join(DATABASE),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    source.execute("VACUUM INTO ?1", [draft.to_string_lossy()])?;
    drop(source);
    std::fs::rename(&draft, own.join(DATABASE))?;
    Ok(())
}

/// Copies a file or a folder with all that is in it. Links stay links, and
/// what is neither a file nor a folder (a socket) is left out.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else if kind.is_file() {
        std::fs::copy(from, to)?;
    } else if kind.is_symlink() {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(to);
            std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_debug_build_starts_its_own_data_folder_from_the_installed_one() {
        let directory = tempfile::tempdir().unwrap();
        let installed = directory.path().join("dev.pumr.app");
        std::fs::create_dir_all(installed.join("shadow/project")).unwrap();
        std::fs::write(installed.join("settings.json"), "{\"theme\":\"dark\"}").unwrap();
        std::fs::write(installed.join("shadow/project/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(installed.join("control.sock"), "").unwrap();
        let database = rusqlite::Connection::open(installed.join(DATABASE)).unwrap();
        database
            .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE chats (name TEXT); INSERT INTO chats VALUES ('first');")
            .unwrap();

        // The other pumr still has the database open while it is copied.
        let own = data_folder(installed.clone());
        assert_eq!(own, directory.path().join("dev.pumr.app.dev"));
        let chats = |folder: &Path| -> Vec<String> {
            let database = rusqlite::Connection::open(folder.join(DATABASE)).unwrap();
            let mut names = database.prepare("SELECT name FROM chats").unwrap();
            let names = names.query_map([], |row| row.get(0)).unwrap();
            names.map(|name| name.unwrap()).collect()
        };
        assert_eq!(chats(&own), ["first"]);
        assert_eq!(
            std::fs::read_to_string(own.join("settings.json")).unwrap(),
            "{\"theme\":\"dark\"}"
        );
        assert!(own.join("shadow/project/HEAD").is_file());
        assert!(!own.join("control.sock").exists());
        assert!(!own.join(format!("{DATABASE}.seed")).exists());

        // From then on each keeps its own: nothing is copied a second time.
        database.execute("INSERT INTO chats VALUES ('second')", []).unwrap();
        std::fs::write(own.join("settings.json"), "{}").unwrap();
        assert_eq!(data_folder(installed.clone()), own);
        assert_eq!(chats(&own), ["first"]);
        assert_eq!(std::fs::read_to_string(own.join("settings.json")).unwrap(), "{}");
        assert_eq!(chats(&installed), ["first", "second"]);
    }

    #[test]
    fn a_debug_build_without_an_installed_pumr_starts_empty() {
        let directory = tempfile::tempdir().unwrap();
        let own = data_folder(directory.path().join("dev.pumr.app"));
        assert_eq!(own, directory.path().join("dev.pumr.app.dev"));
        assert!(!own.join(DATABASE).exists());
    }

    #[test]
    fn the_data_folders_of_both_builds_are_named_by_either() {
        let installed = Path::new("/data/dev.pumr.app");
        let folders = data_folders(installed);
        assert_eq!(
            folders,
            [
                installed.to_path_buf(),
                Path::new("/data/dev.pumr.app.dev").to_path_buf()
            ]
        );
        // The one this build keeps its data in is among them.
        assert!(folders.contains(&data_folder(installed.to_path_buf())));
    }

    #[test]
    fn command_rule_migration_through_flattened_settings_preserves_other_fields() {
        let exact = json!({"kind": "exact", "value": "pnpm test '*'"});
        let glob = json!({"kind": "glob", "value": "pnpm *"});
        for (allows, denies, expected_allows, expected_denies) in [
            (
                json!(["pnpm *", "pnpm build"]),
                json!(["rm *"]),
                json!([]),
                json!([{"kind": "glob", "value": "rm *"}]),
            ),
            (
                json!(["old *", exact, glob]),
                json!([exact, "rm *", glob]),
                json!([exact, glob]),
                json!([exact, {"kind": "glob", "value": "rm *"}, glob]),
            ),
            (
                json!([exact, glob]),
                json!([glob, exact]),
                json!([exact, glob]),
                json!([glob, exact]),
            ),
        ] {
            let mut original = serde_json::to_value(Settings::default()).unwrap();
            original["defaultSystemPrompt"] = json!("Custom prompt");
            original["language"] = json!("de");
            original["theme"] = json!("custom");
            original["mcpFolders"] = json!(["/custom/mcp"]);
            original["extraFolders"] = json!(["/custom/files"]);
            original["allowedWebsites"] = json!(["*.example.com"]);
            original["deniedWebsites"] = json!(["ads.example.com"]);
            original["commandRules"] = allows;
            original["deniedCommandRules"] = denies;
            let migrated: Settings = serde_json::from_value(original.clone()).unwrap();
            original["commandRules"] = expected_allows;
            original["deniedCommandRules"] = expected_denies;
            let serialized = serde_json::to_value(&migrated).unwrap();
            assert_eq!(serialized, original);
            let roundtrip: Settings = serde_json::from_value(serialized.clone()).unwrap();
            assert_eq!(serde_json::to_value(roundtrip).unwrap(), serialized);
        }
    }

    #[test]
    fn missing_command_rule_fields_keep_settings_defaults() {
        for input in [
            json!({"theme": "custom"}),
            json!({"theme": "custom", "commandRules": ["pnpm *"]}),
            json!({"theme": "custom", "deniedCommandRules": ["rm *"]}),
        ] {
            let settings: Settings = serde_json::from_value(input.clone()).unwrap();
            assert!(settings.permissions.command_rules.is_empty());
            assert_eq!(settings.appearance.theme, "custom");
            let expected = if input.get("deniedCommandRules").is_some() {
                vec![CommandRule::Glob("rm *".into())]
            } else {
                Vec::new()
            };
            assert_eq!(settings.permissions.denied_command_rules, expected);
            assert!(settings.permissions.ignore_gitignored);
        }
    }

    #[test]
    fn version_zero_settings_migrate_to_opencode_style_defaults_once() {
        let mut settings = Settings::default();
        settings.permissions.auto_approve_project_commands = false;
        settings.permissions.permission_defaults.command = "once".to_string();
        settings.permissions.permission_defaults.folder = "once".to_string();

        assert!(migrate_settings(&mut settings));
        assert_eq!(settings.settings_version, SETTINGS_VERSION);
        assert!(settings.permissions.auto_approve_project_commands);
        assert_eq!(settings.permissions.permission_defaults.command, "session");
        assert_eq!(settings.permissions.permission_defaults.folder, "session");
        // Websites keep the single-use default.
        assert_eq!(settings.permissions.permission_defaults.website, "once");

        // The migration runs exactly once, so an explicit opt-out afterwards
        // is never flipped back.
        settings.permissions.auto_approve_project_commands = false;
        settings.permissions.permission_defaults.command = "once".to_string();
        assert!(!migrate_settings(&mut settings));
        assert!(!settings.permissions.auto_approve_project_commands);
        assert_eq!(settings.permissions.permission_defaults.command, "once");
    }

    fn saved_prompt<'a>(settings: &'a mut Settings, id: &str) -> &'a mut UserSystemPrompt {
        settings
            .prompts
            .user_system_prompts
            .iter_mut()
            .find(|prompt| prompt.id == id)
            .unwrap()
    }

    fn bugfix_prompt(settings: &mut Settings) -> &mut UserSystemPrompt {
        saved_prompt(settings, BUGFIX_PROMPT_ID)
    }

    #[test]
    fn the_saved_bugfixer_prompt_is_renamed_to_bugfix() {
        // What a version 1 file holds: the prompt under its first name.
        let mut settings = Settings::default();
        settings.settings_version = 1;
        settings.permissions.auto_approve_project_commands = false;
        let original = superseded_prompts::texts(BUGFIX_PROMPT_ID)[0];
        assert!(original.starts_with("# Bugfixer\n"));
        let prompt = bugfix_prompt(&mut settings);
        prompt.name = "Bugfixer".to_string();
        prompt.prompt = original.to_string();

        assert!(migrate_settings(&mut settings));
        assert_eq!(settings.settings_version, SETTINGS_VERSION);
        let prompt = bugfix_prompt(&mut settings);
        assert_eq!(prompt.name, "Bugfix");
        assert_eq!(prompt.prompt, default_bugfix_prompt());
        // The earlier migration is not run a second time.
        assert!(!settings.permissions.auto_approve_project_commands);
        assert!(!migrate_settings(&mut settings));
    }

    #[test]
    fn a_bugfixer_prompt_the_user_changed_keeps_its_name_and_text() {
        let mut settings = Settings::default();
        settings.settings_version = 1;
        let prompt = bugfix_prompt(&mut settings);
        prompt.name = "Bug hunter".to_string();
        prompt.prompt = "My own steps.".to_string();

        assert!(migrate_settings(&mut settings));
        let prompt = bugfix_prompt(&mut settings);
        assert_eq!(prompt.name, "Bug hunter");
        assert_eq!(prompt.prompt, "My own steps.");
    }

    #[test]
    fn a_builtin_prompt_the_user_never_edited_gets_its_new_text() {
        let mut earlier_texts = 0;
        for builtin in default_user_system_prompts() {
            for earlier in superseded_prompts::texts(&builtin.id) {
                // What a version 2 file holds: the text an earlier version wrote.
                let mut settings = Settings::default();
                settings.settings_version = 2;
                saved_prompt(&mut settings, &builtin.id).prompt = earlier.to_string();

                assert!(migrate_settings(&mut settings));
                assert_eq!(settings.settings_version, SETTINGS_VERSION);
                let prompt = saved_prompt(&mut settings, &builtin.id);
                assert_eq!(prompt.prompt, builtin.prompt, "{}", builtin.id);
                assert_eq!(prompt.name, builtin.name);
                earlier_texts += 1;
            }
        }
        // Two each for the code review and the bugfix prompt.
        assert_eq!(earlier_texts, 6);
    }

    #[test]
    fn a_builtin_prompt_the_user_edited_keeps_its_text() {
        let earlier = superseded_prompts::texts("code-review")[0];
        let edited = format!("{earlier}\n- Answer in bullet points.");
        let mut settings = Settings::default();
        settings.settings_version = 2;
        saved_prompt(&mut settings, "code-review").prompt = edited.clone();
        // A prompt of the user's own is not a built-in one, whatever it says.
        settings.prompts.user_system_prompts.push(UserSystemPrompt {
            id: "custom-1".to_string(),
            name: "My review".to_string(),
            prompt: earlier.to_string(),
        });

        assert!(migrate_settings(&mut settings));
        assert_eq!(saved_prompt(&mut settings, "code-review").prompt, edited);
        assert_eq!(saved_prompt(&mut settings, "custom-1").prompt, earlier);
    }

    #[test]
    fn settings_that_predate_a_builtin_prompt_get_it_after_the_users_own() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut stored = Settings::default();
        stored.settings_version = SETTINGS_VERSION;
        stored
            .prompts
            .user_system_prompts
            .retain(|prompt| prompt.id != "test-writer");
        stored.prompts.user_system_prompts.push(UserSystemPrompt {
            id: "custom-1".to_string(),
            name: "Release notes".to_string(),
            prompt: "Write the release notes.".to_string(),
        });
        save_settings(&path, &stored).unwrap();

        let settings = load_settings(&path);
        let prompts = &settings.prompts.user_system_prompts;
        let ids: Vec<&str> = prompts.iter().map(|prompt| prompt.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "ui-ux-designing",
                "code-review",
                "documentation-writer",
                BUGFIX_PROMPT_ID,
                "custom-1",
                "test-writer"
            ]
        );
        assert_eq!(prompts[4].prompt, "Write the release notes.");
        assert_eq!(prompts[5].name, "Test Writer");
        assert_eq!(prompts[5].prompt, default_test_writer_prompt());
    }

    /// Settings files hold the text of every prompt, so a text that changes
    /// reaches existing installations only when the text it had is listed in
    /// `superseded_prompts` and `SETTINGS_VERSION` is raised. A digest here
    /// changes together with those two, or alone while the text it replaces
    /// was never released.
    #[test]
    fn a_builtin_prompt_text_changes_only_with_its_earlier_text_on_record() {
        use sha2::{Digest, Sha256};
        let digests = [
            ("ui-ux-designing", "1130280e1720bf09"),
            ("code-review", "8756d7b173b255e8"),
            ("documentation-writer", "5cf1df045f201e33"),
            (BUGFIX_PROMPT_ID, "a9f91d3ffba29277"),
            ("test-writer", "276b6f5852dc99f1"),
        ];
        let prompts = default_user_system_prompts();
        assert_eq!(prompts.len(), digests.len());
        for (prompt, (id, digest)) in prompts.iter().zip(digests) {
            assert_eq!(prompt.id, id);
            assert!(prompt.prompt.starts_with("# "), "{id} has no heading");
            let text = prompt.prompt.as_str();
            assert!(!superseded_prompts::texts(id).contains(&text), "{id}");
            let actual: String = Sha256::digest(text.as_bytes())[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(
                actual,
                digest,
                "the text of the built-in prompt \"{id}\" changed: see the comment on this test"
            );
        }
    }

    #[test]
    fn a_broken_settings_file_is_backed_up_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let broken = "{ \"theme\": \"dark\", oops";
        std::fs::write(&path, broken).unwrap();

        let settings = load_settings(&path);
        assert_eq!(settings.settings_version, SETTINGS_VERSION);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.broken-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(backups[0].path()).unwrap(), broken);
    }

    #[test]
    fn atomic_writes_replace_the_file_and_leave_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("marketplaces.json");
        write_file_atomic(&path, b"[\"a\"]", false).unwrap();
        write_file_atomic(&path, b"[\"b\"]", true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[\"b\"]");
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["marketplaces.json"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn load_settings_migrates_version_zero_files_and_rewrites_them() {
        let unique = format!(
            "pumr-config-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        // A pre-versioning file: no settingsVersion, old defaults materialised.
        let mut stored = serde_json::to_value(Settings::default()).unwrap();
        stored.as_object_mut().unwrap().remove("settingsVersion");
        stored["autoApproveProjectCommands"] = json!(false);
        stored["permissionDefaults"] =
            json!({"website": "once", "command": "once", "folder": "once"});
        std::fs::write(&path, serde_json::to_string_pretty(&stored).unwrap()).unwrap();

        let settings = load_settings(&path);
        assert_eq!(settings.settings_version, SETTINGS_VERSION);
        assert!(settings.permissions.auto_approve_project_commands);
        assert_eq!(settings.permissions.permission_defaults.command, "session");
        assert_eq!(settings.permissions.permission_defaults.folder, "session");

        // The migrated file was persisted, so reloading does not migrate again.
        let reloaded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(reloaded["settingsVersion"], json!(SETTINGS_VERSION));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn inline_code_is_left_to_the_sandbox_unless_switched_off() {
        // A file from before the setting existed.
        let mut stored = serde_json::to_value(Settings::default()).unwrap();
        assert!(stored
            .as_object_mut()
            .unwrap()
            .remove("sandboxInlineCode")
            .is_some());
        let settings: Settings = serde_json::from_value(stored.clone()).unwrap();
        assert!(settings.permissions.sandbox_inline_code);

        stored["sandboxInlineCode"] = json!(false);
        let settings: Settings = serde_json::from_value(stored).unwrap();
        assert!(!settings.permissions.sandbox_inline_code);
    }
}
