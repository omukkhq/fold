use fold_core::HumanName;
use fold_core::codes;
use fold_core::policy::{SharedClass, SocketCommand, can_run_shared_command};
use proptest::prelude::*;

proptest! {
    #[test]
    fn a_sign_in_link_is_allowed_only_for_the_callers_own_name(
        caller in "[a-z0-9][a-z0-9_-]{0,31}",
        other in "[a-zA-Z0-9._ -]{0,40}",
        own in any::<bool>(),
    ) {
        let human = HumanName::parse(&caller).unwrap();
        let asked = if own { caller.clone() } else { other };
        let result = can_run_shared_command(
            &human,
            &SocketCommand::WebSignIn { for_name: Some(asked.clone()) },
        );
        if asked == caller {
            prop_assert_eq!(result, Ok(SharedClass::WebSignIn));
        } else {
            prop_assert_eq!(result.unwrap_err().code(), codes::SHARED_COMMAND_REFUSED);
        }
    }
}
