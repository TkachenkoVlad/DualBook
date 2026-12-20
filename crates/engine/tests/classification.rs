//! Mainnet receipt excerpts. Only wallet transfers and position logs used by
//! the ledger are retained. The timestamp is synthetic and no network is used.
use dualbook_chain::{
    Fetcher, NodeConfig,
    etherscan::Row,
    node::{Receipt, parse_receipt},
    transport::Replay,
};
use dualbook_engine::real::{
    ai::Moved,
    books::Booked,
    close,
    compute::Computed,
    decide,
    events::{self, Kind},
    harvest,
    ledger::{self, Entity, WalletData},
    rules::RULES,
    settings,
};
use dualbook_evidence::Evidence;
use dualbook_types::{CheckId, CheckStatus};
use serde_json::json;
use std::collections::HashMap;

const REPAY: &str = include_str!("fixtures/morpho-s154.json");
const FINAL_REPAY: &str = include_str!("fixtures/morpho-s356.json");
const AAVE: &str = include_str!("fixtures/aave.json");
const ROUTER: &str = include_str!("fixtures/router.json");

fn receipt(raw: &str) -> Receipt {
    let v: serde_json::Value = serde_json::from_str(raw).unwrap();
    parse_receipt(v["transactionHash"].as_str().unwrap(), &v).unwrap()
}

fn classify(r: Receipt) -> (Kind, Vec<harvest::Case>) {
    replay(r, None)
}

fn replay(r: Receipt, previous: Option<&str>) -> (Kind, Vec<harvest::Case>) {
    let data = [WalletData {
        address: r.from.clone(),
        normal: vec![Row(
            json!({"hash": r.hash, "to": r.to, "timeStamp": "1770881267", "value": "0"}),
        )],
        ..Default::default()
    }];
    let receipts = HashMap::from([(r.hash.clone(), r)]);
    let mut f = Fetcher::new(
        Evidence::in_memory().unwrap(),
        Box::new(Replay::default()),
        None,
        NodeConfig::drpc_public(),
    )
    .offline();
    let moves = ledger::movements(&data, &receipts, &RULES);
    let mut events =
        events::classify(&mut f, &RULES, &Entity::new(&data), &moves, &receipts).unwrap();
    assert_eq!(events.len(), 1);
    let cases = harvest::cases(&RULES, &data, &moves, &receipts, &events);
    if !cases.is_empty() {
        if let Some(answer) = previous {
            f.evidence
                .add(
                    dualbook_evidence::Kind::Decision,
                    decide::USER_SOURCE,
                    &decide::answer_key(&cases[0].tx),
                    &serde_json::to_vec(&json!({"answer":answer,"reason":"Previous assessment"}))
                        .unwrap(),
                )
                .unwrap();
        }
        let ai = decide::ai_pass(
            &mut f,
            &RULES,
            &data,
            &moves,
            &receipts,
            &mut events,
            None,
            &mut |_, _, _| {},
        );
        assert_eq!(ai.len(), 1);
        assert!(ai[0].booked.is_none() && ai[0].verdict.is_none());
        assert_eq!(ai[0].why, cases[0].why);
        assert_eq!(
            ai[0].user.as_ref().map(|u| u.answer.as_str()),
            previous.filter(|a| *a == "other")
        );
        let b = Booked {
            ai,
            events: events.clone(),
            as_of: events[0].time,
            ..Default::default()
        };
        let computed = Computed {
            booked: Some(b),
            ..Default::default()
        };
        let checks = close::checks(
            &RULES,
            &computed,
            &[],
            &settings::period(),
            &close::SyncState::default(),
            &settings::demo_company(),
        );
        assert!(
            checks
                .iter()
                .any(|c| c.id == CheckId::NoOpenItems
                    && matches!(c.status, CheckStatus::Fail { .. }))
        );
    }
    (events.pop().unwrap().kind, cases)
}

fn requires_review(raw: &str, protocol: &str) {
    let (kind, cases) = classify(receipt(raw));
    assert_eq!(cases.len(), 1, "expected an exception, got {kind:?}");
    let case = &cases[0];
    assert!(case.review_only);
    assert!(matches!(kind, Kind::ManualReview { .. }));
    assert!(case.why.contains(protocol), "{}", case.why);
    let moved = Moved::of(&RULES, case);
    for by_user in [false, true] {
        assert!(
            decide::settle(
                &RULES,
                case,
                &moved,
                "swap",
                by_user,
                &mut Default::default()
            )
            .is_err()
        );
    }
}

#[test]
fn morpho_repayment_and_collateral_release_are_not_a_swap() {
    requires_review(REPAY, "Morpho");
}

#[test]
fn morpho_final_repayment_with_refund_requires_review() {
    requires_review(FINAL_REPAY, "Morpho");
}

#[test]
fn changing_aave_reserves_without_wallet_underlyings_requires_review() {
    requires_review(AAVE, "Aave");
}

#[test]
fn genuine_router_swap_still_books() {
    assert!(matches!(classify(receipt(ROUTER)).0, Kind::Swap));
}

#[test]
fn unrelated_morpho_activity_and_lookalike_emitters_do_not_block_a_swap() {
    for wrong_emitter in [true, false] {
        let mut r = receipt(ROUTER);
        let mut logs = receipt(REPAY).logs;
        logs.retain(|l| l.topics.len() == 4);
        assert_eq!(logs.len(), 2);
        if wrong_emitter {
            for l in &mut logs {
                l.address = r.to.clone().unwrap();
                l.topics[2] = format!("0x{:0>64}", &r.from[2..]);
                l.topics[3] = l.topics[2].clone();
            }
        }
        r.logs.extend(logs);
        assert!(matches!(classify(r).0, Kind::Swap));
    }
}

#[test]
fn either_morpho_position_event_is_enough_even_through_a_router() {
    for index in [1, 2] {
        let mut r = receipt(REPAY);
        r.logs.remove(index);
        assert!(matches!(classify(r).0, Kind::ManualReview { .. }));
    }
}

#[test]
fn transferring_an_atoken_alone_does_not_imply_withdrawal_or_distribution() {
    let mut r = receipt(AAVE);
    r.logs.truncate(1);
    assert!(matches!(classify(r).0, Kind::ManualReview { .. }));
}

#[test]
fn revised_receipt_rules_reopen_a_prior_swap_but_preserve_a_review_acknowledgement() {
    for answer in ["swap", "other"] {
        let (kind, cases) = replay(receipt(REPAY), Some(answer));
        assert!(matches!(kind, Kind::ManualReview { .. }));
        assert!(cases[0].review_only);
    }
}

#[test]
fn ambiguous_external_movements_cannot_be_pooled_at_the_largest_counterparty() {
    let mut r = receipt(ROUTER);
    let mut extra = r.logs[1].clone();
    extra.topics[2] = format!("0x{:0>64}", &r.to.as_deref().unwrap()[2..]);
    r.logs.push(extra);
    // Simulate a receipt mint so the case reaches the unmapped protocol path.
    r.logs[0].topics[1] = format!("0x{:064x}", 0);
    let (kind, cases) = classify(r);
    assert!(matches!(kind, Kind::Unbooked { .. }));
    assert!(cases[0].review_only);
    assert!(
        cases[0]
            .legs
            .iter()
            .any(|leg| leg.symbol == "USDT" && leg.counterparty.is_none())
    );
}
