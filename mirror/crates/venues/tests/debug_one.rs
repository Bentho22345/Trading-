use mirror_common::tx::TxView;
use mirror_venues::*;
#[test]
#[ignore]
fn debug_one() {
    let f = std::env::var("FX").unwrap();
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    let tx = TxView::from_rpc_json(&v).unwrap();
    let leader = *tx.fee_payer().unwrap();
    println!("leader {leader} signers {:?}", tx.signers());
    let m = tx.meta.as_ref().unwrap();
    let li = 0;
    println!("sol {} -> {} fee {}", m.pre_balances[li], m.post_balances[li], m.fee);
    for t in &m.pre_token {
        println!("pre  idx{} {} owner {:?} {}", t.account_index, t.mint, t.owner, t.amount);
    }
    for t in &m.post_token {
        println!("post idx{} {} owner {:?} {}", t.account_index, t.mint, t.owner, t.amount);
    }
    for (i, k) in tx.account_keys.iter().enumerate() {
        if m.pre_balances[i] != m.post_balances[i] {
            println!("  {i} {k} {} -> {}", m.pre_balances[i], m.post_balances[i]);
        }
    }
    for (ix, top) in tx.all_instructions() {
        println!("ix top={top} prog={} n={} data={:02x?}", tx.key(ix.program_idx).unwrap(), ix.accounts.len(), &ix.data[..ix.data.len().min(9)]);
    }
    println!("{:?}", decode_meta(&tx, &leader, &Programs::mainnet(), &TipAccounts::with_defaults()));
    println!("{:?}", decode_raw(&tx.without_meta(), &leader, &Programs::mainnet(), &|_| None));
}
