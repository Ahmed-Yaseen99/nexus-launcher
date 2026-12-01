use super::*;
use serde_json::json;
pub(crate) fn fixture() -> (Value, Vec<u8>) {
    let commit = "a".repeat(40);
    let tag = "runtime-11.0-gaaaaaaaa";
    let base = "nexus-runtime-11.0-gaaaaaaaa";
    let names = [
        format!("{base}-x86_64.tar.xz"),
        format!("{base}-x86_64.sha512sum"),
        format!("{base}-source.tar.xz"),
        format!("{base}-source.sha512sum"),
    ];
    let files: Vec<_> = names
        .iter()
        .map(|name| json!({"name":name,"size":128,"sha256":"b".repeat(64)}))
        .collect();
    let raw=serde_json::to_vec(&json!({"schema":1,"kind":"runtime","repository":"domsvoboda/nexus-runtime","ref":"refs/heads/main","arch":"x64","commit":commit,"runId":"123456","sourceGraph":{"proton":commit,"wine":"c".repeat(40),"xgameruntime":"d".repeat(40)},"requiresLauncherVersion":"0.5.1","requiresBackendVersion":"0.2.0","files":files,"validation":{"nativeGateCount":12,"treeSha256":"e".repeat(64),"resultsSha256":"f".repeat(64),"realGameTest":false,"stableApproved":false}})).unwrap();
    let mut assets:Vec<_>=names.iter().map(|name|json!({"name":name,"size":128,"browser_download_url":format!("https://github.com/domsvoboda/nexus-runtime/releases/download/{tag}/{name}")})).collect();
    assets.push(json!({"name":"candidate.json","size":raw.len(),"browser_download_url":format!("https://github.com/domsvoboda/nexus-runtime/releases/download/{tag}/candidate.json")}));
    (
        json!({"draft":false,"prerelease":false,"tag_name":tag,"target_commitish":"main","published_at":"2026-11-23T00:00:00Z","assets":assets}),
        raw,
    )
}
#[test]
fn component_release_metadata_binds_exact_binary_source_channel_arch_and_candidate_hash() {
    let (value, raw) = fixture();
    let release = parse_release("nexus", false, &value).unwrap();
    let result = parse_candidate(&raw, &release).unwrap();
    assert_eq!(result.commit, "a".repeat(40));
    assert_eq!(
        result.candidate_sha256,
        format!("{:x}", Sha256::digest(&raw))
    );
    assert_eq!(result.required_backend, "0.2.0");
    assert!(parse_release("nexus", true, &value).is_err());
    assert!(parse_release("nexus-cachyos", false, &value).is_err());
}
#[test]
fn component_release_metadata_refuses_redirected_duplicate_and_wrong_host_assets() {
    let (value, _) = fixture();
    let mut wrong = value.clone();
    wrong["assets"][0]["browser_download_url"] = json!("https://other.invalid/runtime.tar.xz");
    assert!(parse_release("nexus", false, &wrong).is_err());
    let mut duplicate = value.clone();
    duplicate["assets"]
        .as_array_mut()
        .unwrap()
        .push(value["assets"][0].clone());
    assert!(parse_release("nexus", false, &duplicate).is_err());
    let mut arm = value.clone();
    let name = arm["assets"][0]["name"]
        .as_str()
        .unwrap()
        .replace("x86_64", "aarch64");
    arm["assets"][0]["name"] = json!(name);
    arm["assets"][0]["browser_download_url"] = json!(format!(
        "https://github.com/domsvoboda/nexus-runtime/releases/download/{}/{name}",
        value["tag_name"].as_str().unwrap()
    ));
    assert!(parse_release("nexus", false, &arm).is_err());
}
#[test]
fn component_candidate_rejects_forged_commit_local_provenance_missing_sources_and_gates() {
    let (value, raw) = fixture();
    let original: Value = serde_json::from_slice(&raw).unwrap();
    let mut invalid = Vec::new();
    let mut v = original.clone();
    v["commit"] = json!("9".repeat(40));
    invalid.push(v);
    let mut v = original.clone();
    v.as_object_mut().unwrap().remove("runId");
    v["localBuild"] = json!(true);
    invalid.push(v);
    let mut v = original.clone();
    v["files"].as_array_mut().unwrap().remove(2);
    invalid.push(v);
    let mut v = original.clone();
    v["validation"]["nativeGateCount"] = json!(16);
    invalid.push(v);
    let mut v = original.clone();
    v["sourceGraph"]["wine"] = json!("unknown");
    invalid.push(v);
    let mut v = original.clone();
    v["requiresBackendVersion"] = json!("newest");
    invalid.push(v);
    for v in invalid {
        let raw = serde_json::to_vec(&v).unwrap();
        let mut selected = parse_release("nexus", false, &value).unwrap();
        selected.candidate.size = raw.len() as u64;
        assert!(parse_candidate(&raw, &selected).is_err());
    }
}

#[test]
fn runtime_release_selection_never_hides_a_malformed_newest_host_candidate() {
    let (valid, _) = fixture();
    let mut broken = valid.clone();
    broken["assets"].as_array_mut().unwrap().remove(0);
    let list = json!([broken, valid]);
    let selected = select_release("nexus", false, &list).unwrap();
    assert_eq!(selected, &list[0]);
    assert!(parse_release("nexus", false, selected).is_err());
}
#[test]
fn runtime_release_selection_skips_only_coherent_other_architecture_not_conflicts() {
    let (valid, _) = fixture();
    let mut arm = valid.clone();
    arm["tag_name"] = json!("runtime-11.0-arm64-gaaaaaaaa");
    for row in arm["assets"].as_array_mut().unwrap() {
        let name = row["name"].as_str().unwrap().replace("x86_64", "aarch64");
        row["name"] = json!(name);
        row["browser_download_url"]=json!(format!("https://github.com/domsvoboda/nexus-runtime/releases/download/runtime-11.0-arm64-gaaaaaaaa/{name}"));
    }
    let list = json!([arm, valid]);
    assert_eq!(select_release("nexus", false, &list).unwrap(), &list[1]);
    let mut conflict = list[1].clone();
    conflict["tag_name"] = json!("runtime-11.0-arm64-gaaaaaaaa");
    assert!(select_release("nexus", false, &json!([conflict, list[1]])).is_err());
}
#[test]
fn runtime_sdk_version_gate_compares_numeric_components_and_refuses_unknown_versions() {
    assert!(version_satisfies("0.2.15", "0.2.9").unwrap());
    assert!(!version_satisfies("0.2.15", "0.3.0").unwrap());
    assert!(version_satisfies("unknown", "0.2.0").is_err());
    assert!(version_satisfies("0.2.015", "0.2.0").is_err());
}

#[test]
fn release_review_defaults_to_stable_and_selects_newest_publication_not_api_order() {
    let (stable,_)=fixture();
    let mut newer_stable=stable.clone();newer_stable["published_at"]="2026-11-25T11:00:00Z".into();
    let mut pre=stable.clone();pre["prerelease"]=true.into();pre["published_at"]="2026-11-25T12:00:00Z".into();
    let mut legacy=stable.clone();legacy["assets"]=json!([]);legacy["published_at"]="2026-11-26T00:00:00Z".into();
    let mut draft=pre.clone();draft["draft"]=true.into();draft["published_at"]="2026-11-26T00:00:00Z".into();
    let list=json!([stable,draft,legacy,pre,newer_stable]);
    assert_eq!(select_for_review("nexus",false,None,&list).unwrap(),&list[4]);
    assert_eq!(select_for_review("nexus",true,None,&list).unwrap(),&list[3]);
    assert_eq!(select_release("nexus",true,&list).unwrap(),&list[3]);
    let mut broken=list[4].clone();broken["assets"].as_array_mut().unwrap().remove(0);
    let newer=json!([list[0],broken]);
    assert!(parse_release("nexus",false,select_for_review("nexus",false,None,&newer).unwrap()).is_err());
}
