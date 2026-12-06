use matou_native_runtime::conversation::{EngineState, EngineStateMachine, EngineTransition};

fn ready() -> EngineStateMachine {
    let mut machine = EngineStateMachine::new();
    machine.apply(EngineTransition::Started).unwrap();
    machine
}

#[test]
fn ready_distinguishes_idle_running_and_waiting_for_multiple_answers() {
    let mut machine = ready();
    assert!(matches!(
        machine.state(),
        EngineState::Ready {
            idle: true,
            root_running: false,
            waiting: false,
            background_tasks: 0,
        }
    ));
    machine.apply(EngineTransition::TurnStarted).unwrap();
    assert!(matches!(
        machine.state(),
        EngineState::Ready {
            idle: false,
            root_running: true,
            waiting: false,
            ..
        }
    ));

    machine.apply(EngineTransition::ApprovalPending).unwrap();
    machine.apply(EngineTransition::ApprovalPending).unwrap();
    machine.apply(EngineTransition::ApprovalAnswered).unwrap();
    assert!(matches!(
        machine.state(),
        EngineState::Ready { waiting: true, .. }
    ));

    machine.apply(EngineTransition::ApprovalAnswered).unwrap();
    assert!(matches!(
        machine.state(),
        EngineState::Ready {
            root_running: true,
            waiting: false,
            ..
        }
    ));
}

#[test]
fn a_background_task_survives_the_end_of_its_root_turn() {
    let mut machine = ready();
    machine.apply(EngineTransition::TurnStarted).unwrap();
    machine
        .apply(EngineTransition::BackgroundTaskStarted)
        .unwrap();
    machine.apply(EngineTransition::TurnEnded).unwrap();
    assert!(matches!(
        machine.state(),
        EngineState::Ready {
            idle: false,
            root_running: false,
            waiting: false,
            background_tasks: 1,
        }
    ));

    machine.apply(EngineTransition::ApprovalPending).unwrap();
    assert!(matches!(
        machine.state(),
        EngineState::Ready {
            root_running: false,
            waiting: true,
            ..
        }
    ));
    machine.apply(EngineTransition::ApprovalAnswered).unwrap();
    machine
        .apply(EngineTransition::BackgroundTaskEnded)
        .unwrap();
    assert!(matches!(
        machine.state(),
        EngineState::Ready {
            idle: true,
            background_tasks: 0,
            ..
        }
    ));
}

#[test]
fn unconfirmed_stop_keeps_recovery_closed_until_stop_is_confirmed() {
    let mut machine = ready();
    machine.apply(EngineTransition::StopRequested).unwrap();
    assert_eq!(machine.state(), &EngineState::Stopping);
    machine.apply(EngineTransition::StopTimedOut).unwrap();
    assert_eq!(machine.state(), &EngineState::StopUnconfirmed);
    let error = machine.apply(EngineTransition::ResumeStarted).unwrap_err();
    assert_eq!(error.from, EngineState::StopUnconfirmed);
    assert_eq!(error.action, EngineTransition::ResumeStarted);
    machine.apply(EngineTransition::StopConfirmed).unwrap();
    assert_eq!(machine.state(), &EngineState::Stopped);
}

#[test]
fn failed_recovery_is_distinct_from_an_unconfirmed_stop() {
    let mut machine = ready();
    machine.apply(EngineTransition::StopRequested).unwrap();
    machine.apply(EngineTransition::StopConfirmed).unwrap();
    machine.apply(EngineTransition::SwitchStarted).unwrap();
    machine.apply(EngineTransition::ResumeStarted).unwrap();
    machine.apply(EngineTransition::ResumeFailed).unwrap();
    assert_eq!(machine.state(), &EngineState::RecoveryFailed);

    let error = machine.apply(EngineTransition::TurnStarted).unwrap_err();
    assert_eq!(error.from, EngineState::RecoveryFailed);
    assert_eq!(error.action, EngineTransition::TurnStarted);
    assert_eq!(machine.state(), &EngineState::RecoveryFailed);

    let generation = machine.generation();
    machine.bump_generation();
    assert_eq!(machine.generation(), generation + 1);
    machine.apply(EngineTransition::ResumeStarted).unwrap();
    machine.apply(EngineTransition::ResumeSucceeded).unwrap();
    assert!(matches!(
        machine.state(),
        EngineState::Ready { idle: true, .. }
    ));
}
