// A file in this directory is compiled and run only through its `mod` line here.
#[cfg(test)]
pub mod common;
#[cfg(test)]
#[path = "../benches/support/fixture.rs"]
pub mod fixture;
#[cfg(test)]
#[path = "../../fold-daemon/tests/common/invariants.rs"]
pub mod invariants;
#[cfg(test)]
#[path = "../benches/support/report.rs"]
pub mod report;
#[cfg(test)]
#[path = "../../fold-daemon/tests/common/roles.rs"]
pub mod roles;
#[cfg(test)]
#[path = "../benches/support/targets.rs"]
pub mod targets;

#[cfg(all(feature = "dev-seed", target_os = "linux"))]
mod acceptance_108_an_omp_reviewer_survives_failures_without_a_second_verdict;
mod acceptance_114_no_client_widens_a_persons_authority;
#[cfg(all(feature = "dev-seed", target_os = "linux"))]
mod acceptance_116_an_omp_task_worker_builds_revises_and_integrates;
#[cfg(all(feature = "dev-seed", target_os = "linux"))]
mod acceptance_118_an_omp_area_lead_and_claude_code_workers_lead_each_other;
#[cfg(all(feature = "dev-seed", target_os = "linux"))]
mod acceptance_119_an_omp_review_lead_assigns_reviewers_and_an_omp_reviewer_fixes_its_checkout;
#[cfg(all(feature = "dev-seed", target_os = "linux"))]
mod acceptance_120_a_supervised_omp_main_plans_starts_leads_and_changes_main;
#[cfg(all(feature = "dev-seed", target_os = "linux"))]
mod acceptance_121_a_person_moves_workers_between_runtimes_at_a_safe_boundary;
mod acceptance_122_the_main_window_moves_from_claude_code_to_omp_and_back;
mod account;
mod adapter;
mod agents_section;
mod area;
mod bench_support;
mod binary;
mod checks_cancel;
mod checks_clean;
mod claude_files;
mod claude_start;
mod cost;
#[cfg(feature = "failpoints")]
mod crash_sigkill;
mod daemon_client;
mod daemon_lock;
#[cfg(not(feature = "dev-seed"))]
mod dev_command;
#[cfg(feature = "dev-seed")]
mod dev_stub;
mod doctor;
mod folder_status;
mod gc;
mod git;
mod git_identity;
mod goals;
mod hook_session_start;
mod hook_stop;
mod init;
mod init_folder;
mod log;
mod mcp_relay;
#[cfg(all(feature = "dev-seed", target_os = "linux"))]
mod mixed_review;
mod news;
mod notify;
mod plans;
mod remote;
mod restart;
#[cfg(feature = "dev-seed")]
mod seed_dev;
mod service_install;
mod shell_env;
#[cfg(target_os = "linux")]
mod shell_run;
mod status;
mod templates;
mod token;
mod transcript;
mod with_git;
