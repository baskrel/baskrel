use baskrel_passkeys::Passkeys;

const RP: &str = "auth.example.com";
const ORIGIN: &str = "https://auth.example.com";

#[test]
fn require_exact_https_origin_for_this_rp() {
    for bad in [
        "http://auth.example.com",
        "https://auth.example.com/staff",
        "https://sibling.example.com",
        "https://child.auth.example.com",
        "https://staff@auth.example.com",
    ] {
        assert!(Passkeys::new(5, RP, bad, || 10).is_err());
    }
    assert!(Passkeys::new(5, RP, ORIGIN, || 10).is_ok());
}

use webauthn_authenticator_rs::{
    prelude::{Url, WebauthnAuthenticator},
    softpasskey::SoftPasskey,
};

fn origin() -> Url {
    Url::parse(ORIGIN).unwrap()
}
fn enroll(keys: &Passkeys, device: &mut SoftPasskey, person: u64) -> Vec<u8> {
    let (options, state) = keys.start_registration(person, "Staff", 40).unwrap();
    let response = device.do_registration(origin(), options).unwrap();
    keys.finish_registration(state, &response).unwrap()
}

#[test]
fn enroll_and_authenticate_only_this_account_on_the_trusted_origin() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    let credential = enroll(&keys, &mut device, 3);
    assert!(keys.start_login(4, 30).is_err());
    let (options, state) = keys.start_login(3, 30).unwrap();
    let response = device.do_authentication(origin(), options).unwrap();
    assert_eq!(response.raw_id, credential);
    assert_eq!(keys.finish_login(state, &response), Ok(3));
    let (_, fresh) = keys.start_login(3, 30).unwrap();
    assert!(keys.finish_login(fresh, &response).is_err());
    let (options, state) = keys.start_login(3, 30).unwrap();
    let response = device
        .do_authentication(
            Url::parse("https://child.auth.example.com").unwrap(),
            options,
        )
        .unwrap();
    assert!(keys.finish_login(state, &response).is_err());
}

#[test]
fn a_supplied_user_handle_must_match_the_account_even_with_a_valid_signature() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (options, state) = keys.start_login(3, 30).unwrap();
    let mut response = device.do_authentication(origin(), options).unwrap();
    response.response.user_handle = Some(vec![7; 16]);
    assert!(keys.finish_login(state, &response).is_err());
}

#[test]
fn verifying_an_older_authentication_cannot_roll_back_a_counting_key() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (options, old) = keys.start_login(3, 30).unwrap();
    let first = device.do_authentication(origin(), options).unwrap();
    let (options, new) = keys.start_login(3, 30).unwrap();
    let second = device.do_authentication(origin(), options).unwrap();
    assert_eq!(keys.finish_login(new, &second), Ok(3));
    assert!(keys.finish_login(old, &first).is_err());
}

use baskrel_access::{
    Access, Actor, Change, Denied, Operation, Outcome, Permission, Profile, Protection, Request,
    Reviewed, Session, Verifier,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Edit;
impl Permission for Edit {
    fn protection(self) -> Protection {
        Protection::Confirm
    }
}
impl Operation for Edit {
    type Permission = Self;
    fn permission(&self) -> Edit {
        Edit
    }
    fn target(&self) -> u64 {
        12
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Edit>) -> bool {
        true
    }
}
fn staff(keys: &Passkeys) -> (Access<Edit, Passkeys>, Session) {
    let mut a = Access::bootstrap(5, 3, [Edit], 99, keys.clone());
    let session = a
        .sign_in(
            Actor {
                store: 5,
                person: 3,
                profile: Profile::Admin,
                client: 2,
            },
            10,
            100,
        )
        .unwrap();
    (a, session)
}
fn sign(keys: &Passkeys, device: &mut SoftPasskey, reviewed: Reviewed) -> baskrel_passkeys::Proof {
    let (options, state) = keys.start_approval(reviewed, 30).unwrap();
    state.respond(device.do_authentication(origin(), options).unwrap())
}
#[test]
fn a_fresh_assertion_authorizes_one_exact_access_challenge() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (mut access, session) = staff(&keys);
    let action = Request::Manage(Change::Assign(4, Profile::Admin));
    let id = access.propose(session, 11, 30, action.clone()).unwrap();
    let separate = access.propose(session, 11, 30, action.clone()).unwrap();
    let reviewed = access
        .review_for_approval(session, 12, id, &action)
        .unwrap();
    let wrong_store = Passkeys::new(6, RP, ORIGIN, || 10).unwrap();
    enroll(&wrong_store, &mut SoftPasskey::new(true), 3);
    assert!(wrong_store.start_approval(reviewed, 30).is_err());
    let reviewed = access
        .review_for_approval(session, 12, id, &action)
        .unwrap();
    let proof = sign(&keys, &mut device, reviewed);
    assert_eq!(
        access
            .confirm(session, 13, separate, &proof, action.clone())
            .unwrap_err(),
        Denied::Proof
    );
    let reviewed = access
        .review_for_approval(session, 13, id, &action)
        .unwrap();
    let proof = sign(&keys, &mut device, reviewed);
    assert!(matches!(
        access.confirm(session, 14, id, &proof, action.clone()),
        Ok(Outcome::Changed)
    ));
    assert!(!keys.verify(id, &proof));
    assert!(access.confirm(session, 15, id, &proof, action).is_err());
}

#[test]
fn ordinary_login_cannot_authorize_a_protected_operation() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (mut access, session) = staff(&keys);
    let id = access
        .propose(session, 11, 30, Request::Perform(Edit))
        .unwrap();
    let reviewed = access
        .review_for_approval(session, 12, id, &Request::Perform(Edit))
        .unwrap();
    let (_, state) = keys.start_approval(reviewed, 30).unwrap();
    let (options, _) = keys.start_login(3, 30).unwrap();
    let proof = state.respond(device.do_authentication(origin(), options).unwrap());
    assert!(!keys.verify(id, &proof));
}

#[test]
fn revocation_rejects_pending_proof_and_enrollment_but_keeps_other_keys() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut lost = SoftPasskey::new(true);
    let credential = enroll(&keys, &mut lost, 3);
    let mut spare = SoftPasskey::new(true);
    enroll(&keys, &mut spare, 3);
    let (mut access, s) = staff(&keys);
    let id = access.propose(s, 11, 30, Request::Perform(Edit)).unwrap();
    let pending = sign(
        &keys,
        &mut lost,
        access
            .review_for_approval(s, 12, id, &Request::Perform(Edit))
            .unwrap(),
    );
    let (options, state) = keys.start_registration(3, "pending", 30).unwrap();
    let response = SoftPasskey::new(true)
        .do_registration(origin(), options)
        .unwrap();
    assert!(keys.revoke(4, &credential).is_err());
    keys.revoke(3, &credential).unwrap();
    assert!(!keys.verify(id, &pending));
    assert!(keys.finish_registration(state, &response).is_err());
    assert!(
        keys.verify(
            id,
            &sign(
                &keys,
                &mut spare,
                access
                    .review_for_approval(s, 12, id, &Request::Perform(Edit))
                    .unwrap()
            )
        )
    );
}

#[test]
fn recovery_requires_fresh_enrollment_and_invalidates_all_prior_states() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (options, login) = keys.start_login(3, 30).unwrap();
    let auth = device.do_authentication(origin(), options).unwrap();
    let (options, state) = keys.start_registration(3, "pending", 30).unwrap();
    let response = SoftPasskey::new(true)
        .do_registration(origin(), options)
        .unwrap();
    assert_eq!(keys.revoke_all(3), Ok(1));
    assert!(keys.start_login(3, 30).is_err());
    let mut replacement = SoftPasskey::new(true);
    enroll(&keys, &mut replacement, 3);
    assert!(keys.finish_registration(state, &response).is_err());
    assert!(keys.finish_login(login, &auth).is_err());
    let (options, fresh) = keys.start_login(3, 30).unwrap();
    let auth = replacement.do_authentication(origin(), options).unwrap();
    assert_eq!(keys.finish_login(fresh, &auth), Ok(3));
}

#[test]
fn approvals_require_current_time_and_fail_on_exact_expiry_or_clock_regression() {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    let clock = Arc::new(AtomicI64::new(10));
    let time = clock.clone();
    let keys = Passkeys::new(5, RP, ORIGIN, move || time.load(Ordering::Relaxed)).unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (mut access, s) = staff(&keys);
    let id = access.propose(s, 11, 40, Request::Perform(Edit)).unwrap();
    let pending = sign(
        &keys,
        &mut device,
        access
            .review_for_approval(s, 12, id, &Request::Perform(Edit))
            .unwrap(),
    );
    let pending2 = sign(
        &keys,
        &mut device,
        access
            .review_for_approval(s, 12, id, &Request::Perform(Edit))
            .unwrap(),
    );
    let (options, login) = keys.start_login(3, 30).unwrap();
    let auth = device.do_authentication(origin(), options).unwrap();
    let (options, enrollment) = keys.start_registration(4, "New", 30).unwrap();
    let reg = SoftPasskey::new(true)
        .do_registration(origin(), options)
        .unwrap();
    clock.store(30, Ordering::Relaxed);
    assert!(!keys.verify(id, &pending));
    assert!(keys.finish_registration(enrollment, &reg).is_err());
    assert!(keys.finish_login(login, &auth).is_err());
    clock.store(29, Ordering::Relaxed);
    assert!(!keys.verify(id, &pending2));
    assert!(keys.start_login(3, 40).is_err());
}

#[test]
fn user_verification_is_required_and_an_invalid_signature_is_rejected() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let (options, _) = keys.start_registration(3, "Staff", 30).unwrap();
    assert!(
        SoftPasskey::new(false)
            .do_registration(origin(), options)
            .is_err()
    );
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (options, state) = keys.start_login(3, 30).unwrap();
    let mut auth = device.do_authentication(origin(), options).unwrap();
    auth.response.signature.clear();
    assert!(keys.finish_login(state, &auth).is_err());
}

#[test]
fn stale_or_unreasonably_long_ceremonies_are_never_issued() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    assert!(keys.start_registration(3, "Staff", 10).is_err());
    assert!(keys.start_registration(3, "Staff", 300011).is_err());
    enroll(&keys, &mut SoftPasskey::new(true), 3);
    assert!(keys.start_login(3, i64::MAX).is_err());
}

#[test]
fn a_valid_assertion_from_an_embedded_cross_origin_frame_is_denied() {
    use sha2::{Digest, Sha256};
    use webauthn_authenticator_rs::AuthenticatorBackendHashedClientData;
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&keys, &mut device, 3);
    let (options, login) = keys.start_login(3, 30).unwrap();
    // Simulate a browser inside a frame. The software authenticator signs
    // this exact context so the test does not rely on a damaged signature.
    let context = serde_json::to_vec(&serde_json::json!({
        "type":"webauthn.get",
        "challenge":serde_json::to_value(&options.public_key).unwrap()["challenge"],
        "origin":ORIGIN,
        "crossOrigin":true,
        "topOrigin":"https://other.example.com"
    }))
    .unwrap();
    let mut auth = device
        .perform_auth(
            Sha256::digest(&context).to_vec(),
            options.public_key,
            30_000,
        )
        .unwrap();
    auth.response.client_data_json = context;
    assert!(keys.finish_login(login, &auth).is_err());
}

#[test]
fn changed_and_expired_requests_cannot_begin_a_passkey_ceremony() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    let (mut access, s) = staff(&keys);
    let action = Request::Manage(Change::Assign(4, Profile::Admin));
    let id = access.propose(s, 11, 30, action.clone()).unwrap();
    let changed = Request::Manage(Change::Assign(5, Profile::Admin));
    assert_eq!(
        access.review_for_approval(s, 12, id, &changed),
        Err(Denied::Mismatch)
    );
    assert_eq!(
        access.review_for_approval(s, 30, id, &action),
        Err(Denied::Expired)
    );
}

#[test]
fn a_passkey_ceremony_cannot_outlive_the_reviewed_operation() {
    let keys = Passkeys::new(5, RP, ORIGIN, || 10).unwrap();
    enroll(&keys, &mut SoftPasskey::new(true), 3);
    let (mut access, session) = staff(&keys);
    let request = Request::Perform(Edit);
    let id = access.propose(session, 11, 30, request.clone()).unwrap();
    let reviewed = access
        .review_for_approval(session, 12, id, &request)
        .unwrap();
    assert!(keys.start_approval(reviewed, 31).is_err());
}

#[cfg(feature = "persistence")]
mod persistence {
    use super::*;

    fn worker() -> Passkeys {
        Passkeys::new(5, RP, ORIGIN, || 10).unwrap()
    }

    fn resume(keys: &Passkeys) -> Passkeys {
        let row = keys.export_account(3).unwrap().unwrap();
        let next = worker();
        next.import_account(3, &row).unwrap();
        next
    }

    #[test]
    fn a_restarted_worker_finishes_registration_and_preserves_the_latest_counter() {
        let mut device = SoftPasskey::new(true);
        let keys = worker();
        let (options, state) = keys.start_registration(3, "Staff", 30).unwrap();
        let bytes = state.into_storage().unwrap();
        let response = device.do_registration(origin(), options).unwrap();
        let keys = resume(&keys);
        let state = keys.restore_registration(3, &bytes).unwrap();
        let credential = keys.finish_registration(state, &response).unwrap();
        let keys = resume(&keys);
        assert_eq!(keys.credential_ids(3).unwrap(), vec![credential]);

        let (options, first) = keys.start_login(3, 30).unwrap();
        let first_response = device.do_authentication(origin(), options).unwrap();
        let (options, second) = keys.start_login(3, 30).unwrap();
        let second_response = device.do_authentication(origin(), options).unwrap();
        let keys = resume(&keys);
        let second = keys
            .restore_login(3, &second.into_storage().unwrap())
            .unwrap();
        assert_eq!(keys.finish_login(second, &second_response), Ok(3));
        let keys = resume(&keys);
        let first = keys
            .restore_login(3, &first.into_storage().unwrap())
            .unwrap();
        assert!(keys.finish_login(first, &first_response).is_err());
    }

    #[test]
    fn account_records_cannot_move_between_people_stores_or_origins_or_replace_current_state() {
        let keys = worker();
        let id = enroll(&keys, &mut SoftPasskey::new(true), 3);
        let row = keys.export_account(3).unwrap().unwrap();
        assert!(worker().import_account(4, &row).is_err());
        for elsewhere in [
            Passkeys::new(7, RP, ORIGIN, || 10).unwrap(),
            Passkeys::new(5, RP, "https://auth.example.com:8443", || 10).unwrap(),
            Passkeys::new(5, "other.example.com", "https://other.example.com", || 10).unwrap(),
        ] {
            assert!(elsewhere.import_account(3, &row).is_err());
        }
        let (_, login) = keys.start_login(3, 30).unwrap();
        keys.revoke(3, &id).unwrap();
        assert!(keys.import_account(3, &row).is_err());
        let replacement = resume(&keys);
        assert!(replacement.credential_ids(3).unwrap().is_empty());
        assert!(
            replacement
                .restore_login(3, &login.into_storage().unwrap())
                .is_err()
        );
    }

    #[test]
    fn invalid_or_unsupported_rows_never_install_credentials() {
        let keys = worker();
        enroll(&keys, &mut SoftPasskey::new(true), 3);
        let row = String::from_utf8(keys.export_account(3).unwrap().unwrap()).unwrap();
        let mut duplicated: serde_json::Value = serde_json::from_str(&row).unwrap();
        let devices = duplicated["V1"][2]["keys"].as_array_mut().unwrap();
        devices.push(devices[0].clone());
        assert!(
            worker()
                .import_account(3, &serde_json::to_vec(&duplicated).unwrap())
                .is_err()
        );
        let damaged = row.replacen("V1", "V9", 1);
        let fresh = worker();
        assert!(fresh.import_account(3, damaged.as_bytes()).is_err());
        assert!(fresh.import_account(3, &row.as_bytes()[1..]).is_err());
        assert_eq!(fresh.export_account(3), Ok(None));
        assert!(fresh.start_login(3, 30).is_err());
    }

    #[test]
    fn stored_approvals_cannot_substitute_login_or_a_different_operation_or_client() {
        let keys = worker();
        let mut device = SoftPasskey::new(true);
        enroll(&keys, &mut device, 3);
        let (mut access, session) = staff(&keys);
        let edit = Request::Perform(Edit);
        let id = access.propose(session, 11, 30, edit.clone()).unwrap();
        let other = access.propose(session, 11, 30, edit.clone()).unwrap();
        let reviewed = access.review_for_approval(session, 12, id, &edit).unwrap();
        let (options, approval) = keys.start_approval(reviewed, 30).unwrap();
        let stored = approval.into_storage().unwrap();
        let response = device.do_authentication(origin(), options).unwrap();
        let (_, login) = keys.start_login(3, 30).unwrap();
        let keys = resume(&keys);
        let mut different = Access::<Edit, _>::bootstrap(5, 3, [Edit], 99, keys.clone());
        let s = different
            .sign_in(
                Actor {
                    client: 8,
                    ..session.actor()
                },
                10,
                100,
            )
            .unwrap();
        let wrong = different.propose(s, 11, 30, edit).unwrap();
        assert_eq!(wrong.key(), id.key());
        assert!(keys.restore_approval(wrong, &stored).is_err());
        assert!(keys.restore_approval(other, &stored).is_err());
        assert!(keys.restore_login(3, &stored).is_err());
        assert!(
            keys.restore_approval(id, &login.into_storage().unwrap())
                .is_err()
        );
        let mut without_profile: serde_json::Value = serde_json::from_slice(&stored).unwrap();
        without_profile["V1"]["Approval"][2]
            .as_object_mut()
            .unwrap()
            .remove("staff_profile");
        assert!(
            keys.restore_approval(id, &serde_json::to_vec(&without_profile).unwrap())
                .is_err()
        );
        let proof = keys
            .restore_approval(id, &stored)
            .unwrap()
            .respond(response);
        assert!(keys.verify(id, &proof));
        assert!(!keys.verify(id, &proof));
    }

    #[test]
    fn restarting_after_expiry_does_not_allow_a_clock_rollback() {
        let keys = worker();
        enroll(&keys, &mut SoftPasskey::new(true), 3);
        let (_, login) = keys.start_login(3, 30).unwrap();
        let state = login.into_storage().unwrap();
        let expired = Passkeys::new(5, RP, ORIGIN, || 30).unwrap();
        expired
            .import_account(3, &keys.export_account(3).unwrap().unwrap())
            .unwrap();
        assert!(expired.restore_login(3, &state).is_err());
        let restarted = resume(&expired);
        restarted.set_floor(expired.last_ms().unwrap()).unwrap();
        restarted.set_floor(1).unwrap();
        assert!(restarted.start_login(3, 40).is_err());
        assert!(restarted.restore_login(3, &state).is_err());
    }
}

#[cfg(feature = "local-development")]
#[test]
fn local_ceremony_requires_the_exact_port_and_preserves_the_https_constructor() {
    let trusted = "http://localhost:4322";
    assert!(Passkeys::new(5, "localhost", trusted, || 10).is_err());
    for port in [0, 80] {
        assert!(Passkeys::localhost(5, port, || 10).is_err());
    }
    let keys = Passkeys::localhost(5, 4322, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    let (options, state) = keys.start_registration(3, "Staff", 40).unwrap();
    let response = device
        .do_registration(Url::parse(trusted).unwrap(), options)
        .unwrap();
    keys.finish_registration(state, &response).unwrap();
    for other in ["http://localhost:4323", "https://localhost:4322"] {
        let (options, state) = keys.start_login(3, 30).unwrap();
        let assertion = device
            .do_authentication(Url::parse(other).unwrap(), options)
            .unwrap();
        assert!(keys.finish_login(state, &assertion).is_err());
    }
    let (options, state) = keys.start_login(3, 30).unwrap();
    let assertion = device
        .do_authentication(Url::parse(trusted).unwrap(), options)
        .unwrap();
    assert_eq!(keys.finish_login(state, &assertion), Ok(3));
}
