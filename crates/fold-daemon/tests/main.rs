// A file in this directory is compiled and run only through its `mod` line here.
#[cfg(test)]
pub mod adoption_support;
#[cfg(test)]
pub mod common;
#[cfg(test)]
pub mod daemon_support;
#[cfg(test)]
pub mod delegation_support;
#[cfg(test)]
pub mod git_support;
#[cfg(test)]
pub mod proposal_tools_support;
#[cfg(test)]
pub mod reviews_support;
#[cfg(test)]
pub mod workers_support;
#[cfg(test)]
pub mod workspaces_support;

mod acceptance_100_main_conversations;
#[cfg(target_os = "linux")]
mod acceptance_101_native_accounts;
mod acceptance_102_approve_goal_and_delegation;
mod acceptance_103_a_permitted_replan_succeeds_and_an_out_of_bounds_replan_creates_no_work;
mod acceptance_104_delegation_stops_at_its_limits;
mod acceptance_105_corrective_work_after_a_failed_criterion;
mod acceptance_106_adopt_existing_tasks_into_a_goal;
mod acceptance_107_goal_cost_counts_each_charge_once;
mod acceptance_109_an_overlapping_start_warns_and_still_starts;
mod acceptance_10_requests;
mod acceptance_110_a_paused_goal_starts_nothing_until_a_person_resumes_it;
mod acceptance_111_a_compact_team_builds_a_small_task_without_a_lead;
mod acceptance_112_knowledge_is_reusable_and_correctable;
mod acceptance_113_a_moved_task_keeps_its_earlier_charges;
mod acceptance_115_a_long_goal_survives_restarts_at_every_boundary;
mod acceptance_117_main_adopts_and_moves_tasks_on_its_own_grounds;
mod acceptance_11_main_agent;
mod acceptance_12_main_direct_change;
mod acceptance_13_human_edit;
mod acceptance_14_human_changes;
mod acceptance_15_genesis_and_git;
mod acceptance_16_reviewer_fix;
mod acceptance_17_stash;
mod acceptance_18_project_checks;
mod acceptance_19_human_asks;
mod acceptance_1_three_sessions;
mod acceptance_20_leads_ask_the_human;
mod acceptance_21_ask_author;
mod acceptance_22_reviewer_resume;
mod acceptance_23_message_resume;
mod acceptance_24_review_plan;
mod acceptance_25_supervised_main;
mod acceptance_26_batch_integration;
mod acceptance_27_request_batch;
mod acceptance_28_untrack;
mod acceptance_29_webhook_notices;
mod acceptance_2_messaging;
mod acceptance_30_proposal_intent;
mod acceptance_31_code_comment_request;
mod acceptance_32_question_sets;
mod acceptance_33_main_answers_worker_questions;
mod acceptance_34_worker_start_folder;
mod acceptance_35_shared_reference_files;
mod acceptance_36_agent_folder_changes;
mod acceptance_37_stash_drop;
mod acceptance_38_folder_reset;
mod acceptance_39_request_wakeup;
mod acceptance_3_parallel_workspaces;
mod acceptance_40_stall_tells_the_lead_first;
mod acceptance_41_a_parked_worker_waits_for_its_leads_go;
mod acceptance_42_turn_waits;
mod acceptance_43_accounts;
mod acceptance_44_login_waits;
mod acceptance_45_request_attachments;
mod acceptance_46_many_workspaces_start;
mod acceptance_47_watch_follows_the_worker;
mod acceptance_48_reviewer_fixes_a_conflict;
mod acceptance_49_a_batch_member_approved_alone_integrates;
mod acceptance_4_live_diff;
mod acceptance_50_a_serial_lane_integrates_in_turn;
mod acceptance_51_main_agent_reads_needs_you;
mod acceptance_52_rename_the_git_branch;
mod acceptance_53_calculated_holds;
mod acceptance_54_an_edit_stops_the_check_run;
mod acceptance_55_a_reviewer_waits_parked_for_a_humans_answer;
mod acceptance_56_setup_in_new_folders;
mod acceptance_57_a_project_limits_its_parallel_check_runs;
mod acceptance_58_a_new_main_session_takes_over;
mod acceptance_59_cancel_a_check_run;
mod acceptance_5_review_and_integrate;
mod acceptance_60_watch_tasks_until_done;
mod acceptance_63_a_stop_cancels_the_workers_check_runs;
mod acceptance_64_a_parked_worker_stays_parked_when_its_checks_end;
mod acceptance_65_a_waiting_worker_never_stalls;
mod acceptance_66_a_check_waits_for_a_build_slot;
mod acceptance_67_the_approving_reviewer_keeps_its_conflict;
mod acceptance_68_the_integration_queue;
mod acceptance_6_dependency_unblocks;
mod acceptance_70_a_queued_conflict_goes_back_before_its_turn;
mod acceptance_72_an_area_denies_commands;
mod acceptance_73_a_lane_refresh_goes_to_its_reviewer;
mod acceptance_74_a_batch_member_goes_back_for_its_lane_refresh;
mod acceptance_75_a_direct_change_goes_first;
mod acceptance_76_a_direct_change_runs_the_integration_checks;
mod acceptance_77_a_worker_in_review_gives_up_its_place;
mod acceptance_78_a_message_that_needs_no_reply_waits_in_the_digest;
#[cfg(feature = "peer-seam")]
mod acceptance_79_shared_project_socket;
mod acceptance_7_conflicting_proposals;
mod acceptance_80_setup_preflight;
mod acceptance_81_draft_plan_publish;
mod acceptance_82_project_reset;
mod acceptance_83_a_check_shows_its_output_and_keeps_its_whole_log;
mod acceptance_84_a_reviewer_asks_the_review_lead_after_30_minutes_without_an_answer;
mod acceptance_85_a_conflict_only_fix_keeps_the_human_approval;
mod acceptance_86_a_restart_runs_the_model_of_the_request_task_area_or_role;
mod acceptance_87_list_check_runs;
mod acceptance_88_a_draft_of_a_stopped_requester_waits_for_main_or_a_human;
mod acceptance_89_a_lane_refresh_hold_ends_when_main_drops_it;
mod acceptance_8_restart_recovery;
mod acceptance_90_main_hand_off_reaches_the_next_session;
mod acceptance_91_a_feature_parent_is_done_after_a_passed_flow_test;
mod acceptance_92_a_done_code_task_reopens_with_its_reason_and_corrected_description;
mod acceptance_93_a_copy_of_main_keeps_its_revision;
mod acceptance_94_setup_and_cleanup_across_a_folders_life;
mod acceptance_95_goal_drafts;
mod acceptance_96_goal_decisions;
mod acceptance_97_supervised_plans;
mod acceptance_98_flow_origins;
mod acceptance_99_goal_evidence;
mod acceptance_9_offline;
mod account_recovery;
mod account_switches;
mod account_usage;
mod accounts;
#[cfg(feature = "failpoints")]
mod accounts_failpoints;
mod adoption;
mod area_profiles;
mod ask_notices;
#[cfg(feature = "failpoints")]
mod ask_notices_failpoints;
mod attention_question;
mod auto_checkpoints;
mod auto_integrate;
#[cfg(feature = "failpoints")]
mod auto_integrate_failpoints;
mod backup_restore;
mod batch_integration;
mod blocked_integration;
mod bounded_lists;
mod changes_checks_file;
mod checklists_service;
mod checks;
#[cfg(feature = "failpoints")]
mod checks_failpoints;
mod checks_gate;
mod checks_integration;
mod checks_repeats;
mod claims_service;
mod claude_probe;
#[cfg(feature = "failpoints")]
mod conflict_give_failpoints;
mod conflicts;
#[cfg(feature = "failpoints")]
mod crash_checkpoint;
#[cfg(feature = "failpoints")]
mod crash_direct_change;
#[cfg(feature = "failpoints")]
mod crash_fold_skills;
#[cfg(feature = "failpoints")]
mod crash_folder;
#[cfg(feature = "failpoints")]
mod crash_git_commit;
#[cfg(feature = "failpoints")]
mod crash_init;
#[cfg(feature = "failpoints")]
mod crash_integration;
#[cfg(feature = "failpoints")]
mod crash_messages;
#[cfg(feature = "failpoints")]
mod crash_record;
#[cfg(feature = "failpoints")]
mod crash_rename_branch;
#[cfg(feature = "failpoints")]
mod crash_reset;
#[cfg(feature = "failpoints")]
mod crash_stash;
#[cfg(feature = "failpoints")]
mod crash_workspace_removal;
mod daemon_shell;
mod decision_lists;
mod delete_archive;
mod deleted_projects;
#[cfg(feature = "failpoints")]
mod deleted_reinit_failpoints;
mod delivery_interruptions;
#[cfg(feature = "failpoints")]
mod delivery_interruptions_failpoints;
mod dependencies_service;
mod diff_routes;
mod direct_changes;
mod direct_queue;
mod enable_git;
mod event_bus;
mod events_service;
mod exclude_file;
mod expected_paths;
mod experiments;
mod flow_tests;
mod fold_skills;
mod folder_reset;
mod folder_runs;
#[cfg(feature = "failpoints")]
mod folder_runs_failpoints;
mod folder_stash;
mod folder_stash_drop;
mod folder_status;
mod gc;
mod git_commits;
mod goal_boundaries;
mod goal_decisions;
mod goal_drafts;
mod goal_evidence;
mod goal_needs_you;
mod goal_wakes;
mod handoffs;
mod http_agents;
mod http_assets;
mod http_auth;
mod http_candidates;
mod http_events_history;
mod http_goals;
mod http_human_edits;
mod http_human_review;
mod http_messages;
mod http_project_overview;
mod http_request_can_decide;
mod http_requests;
mod http_review_batches;
mod http_review_checkouts;
mod http_reviews;
mod http_tasks;
mod http_transport;
mod http_workspaces;
mod human_changes;
mod human_edits;
mod human_review;
mod human_review_all;
mod human_tasks;
mod inbox_probe;
mod integration;
mod integration_queue;
mod knowledge;
mod lease_sweeper;
mod live_state;
mod login_lifecycle;
mod login_waits;
mod main_area;
mod main_change;
mod main_copies;
mod main_handoffs;
mod main_role;
mod main_task_moves;
mod mcp_activity;
mod mcp_area_filters;
mod mcp_ask_reopen;
mod mcp_compact_reads;
mod mcp_footer;
mod mcp_handshake;
mod mcp_identity;
mod mcp_messages;
mod mcp_repeats;
mod mcp_requests;
mod mcp_review_batches;
mod mcp_reviews;
mod mcp_shared_file;
mod mcp_tasks;
mod mcp_tool_loading;
mod mcp_wait_for_events;
mod mcp_workspace_tools;
mod mcp_workspaces;
mod message_answer_beyond_limits;
mod message_answer_owed_work;
#[cfg(feature = "failpoints")]
mod message_answer_owed_work_failpoints;
#[cfg(feature = "failpoints")]
mod message_answer_start_window_failpoints;
mod milestone_plans;
mod needs_you_clock;
mod needs_you_shared;
mod no_proposal_tasks;
mod notifications;
mod omp_settings_probe;
mod one_area;
mod openapi;
mod owed_conflicts;
mod owed_work_time_order;
#[cfg(feature = "failpoints")]
mod owed_work_time_order_failpoints;
mod own_work_starts;
#[cfg(feature = "failpoints")]
mod own_work_starts_failpoints;
mod pending_review_fixes;
#[cfg(feature = "failpoints")]
mod plan_failpoints;
mod plan_keys;
mod presence_events;
mod project_folder;
mod project_git;
mod project_pause;
#[cfg(feature = "failpoints")]
mod project_reset_failpoints;
mod projects;
mod proposals;
mod pull;
mod push;
mod push_requests;
#[cfg(feature = "failpoints")]
mod queue_launch_failpoints;
mod ready;
mod recompute;
mod recompute_facts;
mod recompute_guard;
mod reconcile;
#[cfg(feature = "failpoints")]
mod reconcile_failpoints;
mod remote_check;
mod removed_projects;
mod request_routing;
mod requests;
mod restart_sessions;
mod review_batches;
mod review_checkouts;
mod review_claims;
mod review_fixes;
mod review_plan_hints;
mod review_plans;
mod review_rights;
mod review_scopes;
mod reviews;
mod runtime_settings;
mod services_agents;
mod services_inbox;
mod services_messages;
mod services_question_sets;
mod session_context;
#[cfg(target_os = "linux")]
mod session_files;
mod session_push;
#[cfg(feature = "failpoints")]
mod shared_file_failpoints;
#[cfg(feature = "failpoints")]
mod shutdown_failpoints;
mod socket_peers;
mod sse_stream;
mod stall_after_review_fix;
mod supervised_main;
mod takeover;
mod task_corrections;
mod task_plan_drafts;
mod task_read;
mod task_views;
mod task_waits;
mod tasks_service;
mod team_modes;
mod tracked_ignored;
mod turn_waits;
mod upgrade_open;
#[cfg(feature = "failpoints")]
mod version_run_race;
mod web_tokens;
mod webhook_notices;
#[cfg(feature = "failpoints")]
mod webhook_notices_failpoints;
mod worker_activity;
mod worker_cost;
mod worker_folders;
mod worker_history;
mod worker_limits;
mod worker_models;
mod worker_park;
mod worker_park_waits;
mod worker_questions;
mod worker_queue;
mod worker_restart;
mod worker_resume;
mod worker_resume_groups;
mod worker_stop_runs;
mod worker_transcript;
mod worker_update;
mod workers;
#[cfg(feature = "failpoints")]
mod workers_failpoints;
mod workspace_cleanup;
mod workspaces_compare;
#[cfg(feature = "failpoints")]
mod workspaces_failpoints;
mod workspaces_git;
mod workspaces_repository;
mod workspaces_service;
#[cfg(feature = "failpoints")]
mod workspaces_tools_failpoints;
