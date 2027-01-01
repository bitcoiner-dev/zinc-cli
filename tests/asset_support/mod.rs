//! Shared Esplora and Ord regtest fixtures for the CLI executable.
use bitcoin::hashes::{sha256, Hash};
use bitcoin::{Address, Amount, Network, OutPoint, ScriptBuf, Transaction, TxIn, TxOut, Txid};
use httpmock::prelude::*;
use serde_json::{json, Value};
use std::str::FromStr;

fn scripthash_hex(script: &ScriptBuf) -> String {
    sha256::Hash::hash(script.as_bytes()).to_string()
}

fn make_funding_tx(payment_addr: &str, taproot_addr: &str) -> Transaction {
    let pay_spk = Address::from_str(payment_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();
    let tap_spk = Address::from_str(taproot_addr)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap()
        .script_pubkey();

    Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([0x11; 32]), 0),
            ..Default::default()
        }],
        output: vec![
            // vout 0: clean cardinal payment UTXO (100,000 sats)
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: pay_spk,
            },
            // vout 1: inscribed taproot UTXO (546 sats)
            TxOut {
                value: Amount::from_sat(546),
                script_pubkey: tap_spk,
            },
        ],
    }
}

fn esplora_tx_json(
    tx: &Transaction,
    block_height: u32,
    block_hash: &str,
    block_time: u64,
) -> Value {
    let txid = tx.compute_txid().to_string();
    let prev_txid = tx.input[0].previous_output.txid.to_string();
    let vin = vec![json!({
        "txid": prev_txid,
        "vout": tx.input[0].previous_output.vout,
        "prevout": {
            "scriptpubkey": "00140000000000000000000000000000000000000000",
            "scriptpubkey_asm": "",
            "scriptpubkey_type": "v0_p2wpkh",
            "value": 100_454 + tx.output[1].value.to_sat()
        },
        "scriptsig": "",
        "scriptsig_asm": "",
        "witness": [],
        "is_coinbase": false,
        "sequence": tx.input[0].sequence.to_consensus_u32()
    })];
    let vout: Vec<Value> = tx
        .output
        .iter()
        .map(|o| {
            let spk_hex = hex::encode(o.script_pubkey.as_bytes());
            json!({
                "scriptpubkey": spk_hex,
                "scriptpubkey_asm": "",
                "scriptpubkey_type": if o.script_pubkey.is_p2tr() { "v1_p2tr" } else { "v0_p2wpkh" },
                "value": o.value.to_sat()
            })
        })
        .collect();

    json!({
        "txid": txid,
        "version": tx.version.0,
        "locktime": tx.lock_time.to_consensus_u32(),
        "vin": vin,
        "vout": vout,
        "size": bitcoin::consensus::encode::serialize(tx).len(),
        "weight": tx.weight().to_wu(),
        "fee": 454,
        "status": {
            "confirmed": true,
            "block_height": block_height,
            "block_hash": block_hash,
            "block_time": block_time
        }
    })
}

pub struct FundedMockBackends {
    pub esplora: MockServer,
    pub ord: MockServer,
    pub funding_tx: Transaction,
    pub funding_txid: String,
    pub inscription_id: String,
    pub block_height: u32,
}

impl FundedMockBackends {
    pub fn start(payment_addr: &str, taproot_addr: &str) -> Self {
        Self::with_assets(
            payment_addr,
            taproot_addr,
            546,
            0,
            5_000_000_001,
            5_000_200_001,
        )
    }

    pub fn with_assets(
        payment_addr: &str,
        taproot_addr: &str,
        postage: u64,
        offset: u64,
        payment_start: u64,
        taproot_start: u64,
    ) -> Self {
        let esplora = MockServer::start();
        let ord = MockServer::start();

        let mut funding_tx = make_funding_tx(payment_addr, taproot_addr);
        funding_tx.output[1].value = Amount::from_sat(postage);
        let funding_txid = funding_tx.compute_txid().to_string();
        let inscription_id = format!("{funding_txid}i0");

        let genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206";
        let block_height: u32 = 1;
        let block_hash = "0000000000000000000000000000000000000000000000000000000000000001";
        let block_time: u64 = 1_700_000_200;

        let pay_spk = funding_tx.output[0].script_pubkey.clone();
        let tap_spk = funding_tx.output[1].script_pubkey.clone();
        let pay_sh = scripthash_hex(&pay_spk);
        let tap_sh = scripthash_hex(&tap_spk);

        let tx_json = esplora_tx_json(&funding_tx, block_height, block_hash, block_time);
        let tx_json_str = tx_json.to_string();

        esplora.mock(|when, then| {
            when.method(GET).path("/blocks/tip/hash");
            then.status(200).body(block_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/blocks/tip/height");
            then.status(200).body(block_height.to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/block-height/0");
            then.status(200).body(genesis_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/block-height/{block_height}"));
            then.status(200).body(block_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/block/{block_hash}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(format!(
                    r#"{{"in_best_chain":true,"height":{block_height},"next_best":null}}"#
                ));
        });
        let blocks_body = json!([{
            "id": block_hash,
            "height": block_height,
            "version": 1,
            "timestamp": block_time,
            "tx_count": 1,
            "size": 200,
            "weight": 800,
            "merkle_root": "0000000000000000000000000000000000000000000000000000000000000000",
            "previousblockhash": genesis_hash,
            "mediantime": block_time,
            "nonce": 0,
            "bits": 0,
            "difficulty": 1
        }])
        .to_string();
        let blocks_body_clone = blocks_body.clone();
        esplora.mock(|when, then| {
            when.method(GET).path("/blocks");
            then.status(200)
                .header("content-type", "application/json")
                .body(blocks_body);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/blocks/{block_height}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(blocks_body_clone);
        });

        // Funded payment scripthash
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{pay_sh}/utxo"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([{
                        "txid": funding_txid,
                        "vout": 0,
                        "status": {
                            "confirmed": true,
                            "block_height": block_height,
                            "block_hash": block_hash,
                            "block_time": block_time
                        },
                        "value": 100_000
                    }])
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{pay_sh}/txs/mempool"));
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{pay_sh}/txs/chain"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!([tx_json]).to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{pay_sh}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"chain_stats":{"tx_count":1,"funded_txo_count":1,"funded_txo_sum":100000,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
        });

        // Funded taproot scripthash (inscribed UTXO)
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{tap_sh}/utxo"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([{
                        "txid": funding_txid,
                        "vout": 1,
                        "status": {
                            "confirmed": true,
                            "block_height": block_height,
                            "block_hash": block_hash,
                            "block_time": block_time
                        },
                        "value": postage
                    }])
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{tap_sh}/txs/mempool"));
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{tap_sh}/txs/chain"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!([tx_json]).to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{tap_sh}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!({"chain_stats":{"tx_count":1,"funded_txo_count":1,"funded_txo_sum":postage,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}).to_string());
        });

        // Fallback empty scripthashes
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/utxo$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/txs").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"chain_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
        });

        // Transaction lookups & outspends
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{funding_txid}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(tx_json_str);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{funding_txid}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "confirmed": true,
                        "block_height": block_height,
                        "block_hash": block_hash,
                        "block_time": block_time
                    })
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/tx/{funding_txid}/outspends"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"[{"spent":false},{"spent":false}]"#);
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/tx/[^/]+/outspend/\d+$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"spent":false}"#);
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/txs/outspends");
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"[[{"spent":false},{"spent":false}]]"#);
        });

        // Ord endpoints: blockheight, blockhash, POST /outputs, GET /inscription/<id>
        ord.mock(|when, then| {
            when.method(GET).path("/blockheight");
            then.status(200).body(block_height.to_string());
        });
        ord.mock(|when, then| {
            when.method(GET).path(format!("/blockhash/{block_height}"));
            then.status(200).body(block_hash);
        });
        let pay_addr_str = payment_addr.to_string();
        let tap_addr_str = taproot_addr.to_string();
        ord.mock(|when, then| {
            when.method(POST).path("/outputs");
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([
                        {
                            "indexed": true,
                            "address": pay_addr_str,
                            "outpoint": format!("{funding_txid}:0"),
                            "transaction": funding_txid,
                            "value": 100_000,
                            "sat_ranges": [[payment_start, payment_start + 100_000]],
                            "inscriptions": [],
                            "spent": false,
                            "runes": {}
                        },
                        {
                            "indexed": true,
                            "address": tap_addr_str,
                            "outpoint": format!("{funding_txid}:1"),
                            "transaction": funding_txid,
                            "value": postage,
                            "sat_ranges": [[taproot_start, taproot_start + postage]],
                            "inscriptions": [inscription_id],
                            "spent": false,
                            "runes": {}
                        }
                    ])
                    .to_string(),
                );
        });
        ord.mock(|when, then| {
            when.method(GET)
                .path(format!("/inscription/{inscription_id}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "id": inscription_id,
                        "number": 42,
                        "satpoint": format!("{funding_txid}:1:{offset}"),
                        "value": postage,
                        "content_type": "text/plain;charset=utf-8"
                    })
                    .to_string(),
                );
        });

        Self {
            esplora,
            ord,
            funding_tx,
            funding_txid,
            inscription_id,
            block_height,
        }
    }
}
