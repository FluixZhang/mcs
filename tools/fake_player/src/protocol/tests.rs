use super::*;

#[test]
fn absent_cookie_declined_pack_and_reconfiguration() {
    let key = b"\x04m:ab";
    let v = Version(766);
    assert_eq!(v.config(0, key).unwrap(), reply(1, b"\x04m:ab\0".to_vec()));
    assert!(v.config(0, b"\x04m:a").is_err());
    assert_eq!(Version(764).config(6, b"").unwrap(), reply(5, vec![1]));
    assert_eq!(
        Version(765).config(7, &[3; 16]).unwrap(),
        reply(5, [[3; 16].as_slice(), &[1]].concat())
    );
    assert_eq!(
        v.play_with_pose(105, &[], &mut Pose::default()).unwrap(),
        Event::Reconfigure((12, vec![]))
    );
    assert!(v.config(11, b"").is_err()); // Never follow transfers.
}

#[test]
fn short_fixed_width_fields_are_not_echoed() {
    let v = Version(777);
    let mut pose = Pose::default();
    assert!(v.config(5, &[0; 5]).is_err());
    assert!(v.play_with_pose(45, &[0; 7], &mut pose).is_err());
    assert!(v.play_with_pose(73, &[0; 60], &mut pose).is_err());
    assert!(v.play_with_pose(106, &[0; 4], &mut pose).is_err());
    assert_eq!(
        v.play_with_pose(11, &[0x82, 1], &mut pose).unwrap(),
        reply(11, 1f32.to_be_bytes().to_vec())
    );
}

#[test]
fn teleport_ack_777_resolves_relative_flags_across_packets() {
    let mut pose = Pose::default();
    for flags in [0u32, 0b10101] {
        let mut p = vec![7];
        for n in [1f64, 2., 3., 4., 5., 6.] {
            p.extend(n.to_be_bytes());
        }
        for n in [45f32, 10.] {
            p.extend(n.to_be_bytes());
        }
        p.extend(flags.to_be_bytes());
        let mut ack = vec![7];
        let (xyz, a) = if flags == 0 {
            ([1f64, 2., 3.], [45f32, 10.])
        } else {
            ([2., 2., 6.], [45., 20.])
        };
        for n in xyz {
            ack.extend(n.to_be_bytes());
        }
        for n in a {
            ack.extend(n.to_be_bytes());
        }
        assert_eq!(
            Version(777).play_with_pose(73, &p, &mut pose).unwrap(),
            Event::Position(vec![(0, ack), (44, vec![])])
        );
    }
}

#[test]
fn only_message_field_of_self_or_disguised_chat_counts() {
    let uuid = [3; 16];
    let mut player = vec![0]; // global index (770+)
    player.extend(uuid);
    player.extend([0, 0]); // index, signature absent
    string(&mut player, "ready-test");
    let v = Version(770);
    assert!(v.matches_echo(ChatKind::Player, &player, &uuid, "ready-test"));
    assert!(!v.matches_echo(ChatKind::Player, &player, &[0; 16], "ready-test"));
    assert!(!v.matches_echo(ChatKind::System, &player, &uuid, "ready-test"));
    let nbt = b"\x0a\x08\0\x04text\0\x0aready-test\x00";
    assert!(v.matches_echo(ChatKind::Profileless, nbt, &uuid, "ready-test"));
    let target = [b"\x08\0\x05other\x01".as_slice(), nbt].concat();
    assert!(!v.matches_echo(ChatKind::Profileless, &target, &uuid, "ready-test"));
    assert!(!v.matches_echo(ChatKind::Profileless, &nbt[..8], &uuid, "ready-test"));
}

#[test]
fn maps_1_20_and_1_20_1_to_protocol_763() {
    assert_eq!(Version::from_release("1.20"), Some(Version(763)));
    assert_eq!(Version::from_release("1.20.1"), Some(Version(763)));
}
