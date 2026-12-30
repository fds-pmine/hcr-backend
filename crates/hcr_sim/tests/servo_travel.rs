//! Simulated joint travel against real servo travel.
//!
//! Every joint angle on the wire is **servo degrees** — what the arm is actually
//! commanded to. So a challenge may configure any range it likes and the
//! simulator will happily fly it, right up until the same program is sent to the
//! hardware, where the gateway rejects the request with HTTP 422.
//!
//! That failure is nasty because it is invisible in every test that does not
//! involve a physical arm: the simulation is self-consistent, the score is
//! self-consistent, and only the metal disagrees. This file makes the firmware's
//! limits a build-time fact so widening a joint past them fails here instead.
//!
//! Cutter Grid raises the stakes. Its planner searches for poses near the joint
//! limits — that is where the reach is — so a range that overstates the hardware
//! produces certified trajectories the arm cannot fly.

use hcr_contract::{ChallengeDefinition, Program, ProgramNode, ServoAxisId};
use hcr_sim::{ReplayOptions, SimError, replay};

const VECTORS: &str = include_str!("fixtures/vectors.json");

/// `AXES` in `hcr-firmware/hcr-gateway/src/robot/axis_config.rs`, converted from the
/// firmware's tenths of a degree.
///
/// Transcribed rather than shared: the firmware is a separate repository built
/// for a different target, and a build-time dependency on it would be a much
/// larger commitment than this table is worth. The cost is that this has to be
/// updated by hand when the hardware changes — which is why the source is named
/// here and the values are spelled out rather than computed.
struct ServoTravel {
    axis: ServoAxisId,
    minimum_deg: f64,
    maximum_deg: f64,
    home_deg: f64,
}

const FIRMWARE_AXES: [ServoTravel; 5] = [
    ServoTravel {
        axis: ServoAxisId::X,
        minimum_deg: 0.0,
        maximum_deg: 180.0,
        home_deg: 90.0,
    },
    ServoTravel {
        axis: ServoAxisId::Y,
        minimum_deg: 0.0,
        maximum_deg: 180.0,
        home_deg: 90.0,
    },
    ServoTravel {
        axis: ServoAxisId::Z,
        minimum_deg: 0.0,
        maximum_deg: 180.0,
        home_deg: 90.0,
    },
    ServoTravel {
        axis: ServoAxisId::B,
        minimum_deg: 0.0,
        maximum_deg: 180.0,
        home_deg: 90.0,
    },
    ServoTravel {
        axis: ServoAxisId::E,
        minimum_deg: 45.0,
        maximum_deg: 100.0,
        home_deg: 90.0,
    },
];

fn shipped_challenge() -> ChallengeDefinition {
    let vectors: serde_json::Value = serde_json::from_str(VECTORS).expect("vectors parse");
    serde_json::from_value(vectors["challenge"].clone()).expect("challenge parses")
}

fn travel_for(axis: ServoAxisId) -> &'static ServoTravel {
    FIRMWARE_AXES
        .iter()
        .find(|candidate| candidate.axis == axis)
        .expect("every servo axis is in the firmware table")
}

/// No joint may ask for more travel than its servo has.
#[test]
fn every_mapped_joint_fits_inside_its_servo() {
    let challenge = shipped_challenge();

    for joint in challenge.robot_config.command_joints() {
        let Some(servo) = &joint.servo else {
            // Simulation-only joints (`shoulderRoll`) have no servo to exceed.
            continue;
        };
        let travel = travel_for(servo.axis);

        assert!(
            joint.min_angle_deg >= travel.minimum_deg,
            "{} bottoms out at {}° but servo {:?} stops at {}°",
            joint.id,
            joint.min_angle_deg,
            servo.axis,
            travel.minimum_deg,
        );
        assert!(
            joint.max_angle_deg <= travel.maximum_deg,
            "{} tops out at {}° but servo {:?} stops at {}°",
            joint.id,
            joint.max_angle_deg,
            servo.axis,
            travel.maximum_deg,
        );
        assert!(
            joint.initial_angle_deg >= joint.min_angle_deg
                && joint.initial_angle_deg <= joint.max_angle_deg,
            "{} rests at {}°, outside its own {}..{}°",
            joint.id,
            joint.initial_angle_deg,
            joint.min_angle_deg,
            joint.max_angle_deg,
        );
    }
}

/// Two joints on one servo would fight each other on the real arm.
#[test]
fn no_two_joints_share_a_servo() {
    let challenge = shipped_challenge();
    let mut claimed: Vec<ServoAxisId> = Vec::new();

    for joint in challenge.robot_config.command_joints() {
        if let Some(servo) = &joint.servo {
            assert!(
                !claimed.contains(&servo.axis),
                "{} claims servo {:?}, which is already driven",
                joint.id,
                servo.axis,
            );
            claimed.push(servo.axis);
        }
    }
}

#[test]
fn servo_commands_match_the_five_firmware_axes() {
    let challenge = shipped_challenge();
    let axes: Vec<_> = challenge
        .robot_config
        .command_joints()
        .map(|joint| (joint.id.as_str(), joint.servo.unwrap().axis))
        .collect();
    assert_eq!(
        axes,
        [
            ("baseYaw", ServoAxisId::X),
            ("shoulder", ServoAxisId::Y),
            ("elbow", ServoAxisId::Z),
            ("wrist", ServoAxisId::B),
            ("gripper", ServoAxisId::E),
        ]
    );
}

#[test]
fn replay_checks_gripper_travel_and_rejects_grid_roll() {
    let challenge = shipped_challenge();
    let run = |id: &str, angle_deg| {
        let program = Program {
            source_block_count: 1,
            nodes: vec![ProgramNode::SetJointAngle {
                joint_id: id.into(),
                angle_deg,
                source_block_id: "test".into(),
            }],
        };
        replay(&challenge, &program, ReplayOptions::default())
    };
    for angle in [45.0, 100.0] {
        let outcome = run("gripper", angle).unwrap();
        assert_eq!(outcome.metrics.executed_command_count, 1);
        assert_eq!(
            outcome.remaining_voxels.len(),
            challenge.initial_hair.voxels.len()
        );
        assert_eq!(
            outcome.metrics.estimated_duration_ms,
            (angle - 50.0).abs() / 60.0 * 1000.0
        );
    }
    assert!(matches!(
        run("gripper", 44.9),
        Err(SimError::AngleOutOfRange { .. })
    ));
    assert!(matches!(
        run("gripper", 100.1),
        Err(SimError::AngleOutOfRange { .. })
    ));
    assert!(matches!(
        run("shoulderRoll", 15.0),
        Err(SimError::UnknownJoint { .. })
    ));
}

/// The firmware homes all axes at 90°, including the gripper.
#[test]
fn every_firmware_axis_homes_at_ninety_degrees() {
    for travel in &FIRMWARE_AXES {
        assert_eq!(
            travel.home_deg, 90.0,
            "servo {:?} homes at {}° instead of the firmware contract's 90°",
            travel.axis, travel.home_deg,
        );
    }
}

/// Every simulated servo mapping centres on its axis's firmware Home.
///
/// The mapping's `centerDeg` is the servo angle that `offsetDeg` corresponds to.
/// If it drifted from the firmware's `home_tenths`, a reset would leave the model
/// and the arm in different poses — and Cutter Grid's entry trajectory starts
/// from exactly that pose.
#[test]
fn servo_mappings_centre_on_the_firmware_home_position() {
    let challenge = shipped_challenge();

    for joint in challenge.robot_config.command_joints() {
        if let Some(servo) = &joint.servo {
            let travel = travel_for(servo.axis);
            assert_eq!(
                servo.center_deg, travel.home_deg,
                "{} centres on {}° but servo {:?} homes at {}°",
                joint.id, servo.center_deg, servo.axis, travel.home_deg,
            );
        }
    }
}
