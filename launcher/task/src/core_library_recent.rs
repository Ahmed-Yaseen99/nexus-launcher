//! Public PC Game Pass editorial order. No account data is sent here.
use std::{collections::HashSet, io::Read, time::Duration};
use serde_json::Value;
use super::{Error, market_code, product_id};

const COLLECTION: &str = "06323672-b8c8-43cc-b0de-32d5a9834749";
const MAX_BYTES: u64 = 256 * 1024;

fn parse(value: &Value) -> Option<Vec<String>> {
    let rows = value.as_array()?;
    let (header, entries) = rows.split_first()?;
    if entries.len() > 1000 || header["siglId"] != COLLECTION
        || !(header["requiresShuffling"] == false || header["requiresShuffling"] == "False") { return None; }
    let mut seen = HashSet::new();
    entries.iter().map(|row| row["id"].as_str().filter(|id| product_id(id) && seen.insert(*id)).map(str::to_owned)).collect()
}

pub(super) fn fetch(market: &str) -> Result<Vec<String>, Error> {
    if !market_code(market) { return Err(Error::OrderUnavailable); }
    let mut url = url::Url::parse("https://catalog.gamepass.com/sigls/v3").map_err(|_| Error::OrderUnavailable)?;
    url.query_pairs_mut().extend_pairs([("id", COLLECTION), ("language", "en-US"), ("market", market),
        ("platformContext", "pc"), ("subscriptionContext", "cfq7ttc0kgq8")]);
    let agent: ureq::Agent = ureq::Agent::config_builder().https_only(true).max_redirects(0)
        .timeout_global(Some(Duration::from_secs(8))).build().into();
    let response = agent.get(url.as_str()).header("Accept", "application/json").call().map_err(|_| Error::OrderUnavailable)?;
    if response.status().as_u16() != 200 { return Err(Error::OrderUnavailable); }
    let mut bytes = Vec::new();
    response.into_body().into_reader().take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| Error::OrderUnavailable)?;
    if bytes.len() as u64 > MAX_BYTES { return Err(Error::OrderUnavailable); }
    let rows = serde_json::from_slice(&bytes).map_err(|_| Error::OrderUnavailable)?;
    parse(&rows).ok_or(Error::OrderUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn public_order_requires_exact_collection_and_unique_pc_product_ids() {
        let header = json!({"siglId": COLLECTION, "requiresShuffling": "False"});
        let a = json!({"id":"9AAAAAAAAAAA"});
        assert_eq!(parse(&json!([header, a])), Some(vec!["9AAAAAAAAAAA".to_owned()]));
        assert_eq!(parse(&json!([header])), Some(Vec::new()));
        for bad in [json!([header,a,a]), json!([header,{"id":"invalid"}]), json!([]),
            json!([{"siglId":"wrong","requiresShuffling":false}]), json!([{"siglId":COLLECTION,"requiresShuffling":true}])] {
            assert!(parse(&bad).is_none());
        }
    }
}
