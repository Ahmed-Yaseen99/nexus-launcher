use super::*;
#[test]
fn component_plan_never_offers_an_update_without_a_known_root() {
    let (plan,targets) = discover_with_launcher(&json!({"settings":{},"games":[]}), &AtomicBool::new(false),|_,_|Ok(b"[]".to_vec())).unwrap();
    assert!(targets.is_empty());
    assert_eq!(plan["nativeApplySupported"], false);
    let rows = plan["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|r| r["state"] == "deferred"));
    assert!(rows
        .iter()
        .all(|r| r["reason"].as_str().is_some_and(|s| !s.is_empty())));
}
#[test]
fn component_release_assessment_requires_matching_candidate_and_source_and_gates_updates() {
    let target = Published {
        tag: "runtime-11.0-g12345678".into(),
        candidate_sha256: "a".repeat(64),
        commit: "b".repeat(40),
        required_launcher: "0.5.1".into(),
        required_backend: "0.2.15".into(),
    };
    let mut item = json!({});
    let pointer = json!({"candidateSha256":target.candidate_sha256,"sourceCommit":target.commit});
    assert!(!assess(&mut item,&pointer,&target,"0.5.1",Some("0.2.15")).unwrap());
    assert_eq!(item["state"], "unchanged");
    let mut wrong = pointer.clone();
    wrong["sourceCommit"] = json!("c".repeat(40));
    assert!(assess(&mut item,&wrong,&target,"0.5.1",Some("0.2.15")).unwrap());
    assert_eq!(item["state"],"ready");
    wrong["candidateSha256"]=json!("d".repeat(64));
    for sdk in [None,Some("0.1.0")] {
        assert!(!assess(&mut item,&wrong,&target,"0.5.1",sdk).unwrap());
        assert_eq!(item["state"],"deferred");
        assert!(item["reason"].as_str().unwrap().contains("native SDK 0.2.15"));
    }
}
#[test]
fn component_status_drops_plan_when_runtime_root_changes_and_cancel_is_read_only() {
    let old = json!({"settings":{"runtimeRoot":"/fixture/old"}});
    let changed = json!({"settings":{"runtimeRoot":"/fixture/new"}});
    let service = Planner {
        job: None,
        last: Some((
            Some(PathBuf::from("/fixture/old")),
            json!({"id":"known-plan"}),
        )),
        ..Planner::default()
    };
    assert_eq!(service.status(&old)["plan"]["id"], "known-plan");
    assert!(service.status(&changed).get("plan").is_none());
    let signal = AtomicBool::new(true);
    assert_eq!(
        discover(&old, &signal).err().expect("Cancellation must fail discovery").kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn family_review_reads_only_two_metadata_objects_and_enforces_requirements_on_first_install() {
    let (row,raw)=release::tests::fixture();
    let list=serde_json::to_vec(&json!([row])).unwrap();
    let policy=Review::parse(&[json!("nexus"),json!({"allowCachyos":false,"allowPrerelease":false})]).unwrap();
    assert!(Review::parse(&[json!("nexus-cachyos"),json!({"allowCachyos":false,"allowPrerelease":false})]).is_err());
    assert!(Review::parse(&[json!("nexus"),json!({"allowCachyos":false,"allowPrerelease":"false"})]).is_err());
    let mut visited=Vec::new();
    let mut fetch=|url:&str,max:u64| {
        visited.push(url.to_owned());
        match url {
            "https://api.github.com/repos/domsvoboda/nexus-runtime/releases?per_page=30"=>{assert_eq!(max,release::METADATA_LIMIT);Ok(list.clone())},
            "https://github.com/domsvoboda/nexus-runtime/releases/download/runtime-11.0-gaaaaaaaa/candidate.json"=>{assert_eq!(max,raw.len() as u64);Ok(raw.clone())},
            _=>panic!("Unexpected network object {url}"),
        }
    };
    let result=review_release(policy,None,"0.5.1","0.2.5",&mut fetch).unwrap();
    assert_eq!(result["id"],"nexus");assert_eq!(result["compatible"],true);assert_eq!(result["installSupported"],true);
    assert_eq!(result["available"]["channel"],"stable");assert_eq!(result["available"]["archiveBytes"],128);
    assert_eq!(result["available"]["archiveName"],"nexus-runtime-11.0-gaaaaaaaa-x86_64.tar.xz");
    let wrong_launcher=review_release(policy,None,"0.5.0","0.2.5",&mut fetch).unwrap();
    assert_eq!(wrong_launcher["compatible"],false);assert!(wrong_launcher["error"].as_str().unwrap().contains("launcher"));
    let wrong_backend=review_release(policy,None,"0.5.1","0.1.5",&mut fetch).unwrap();
    assert_eq!(wrong_backend["compatible"],false);assert!(wrong_backend["error"].as_str().unwrap().contains("backend"));
    assert_eq!(visited.len(),6);
    eprintln!("[runtime-release-review] no-runtime-root-needed=true metadata-only=true launcher-and-sdk-pins-checked=true preview-only-fetch=true");
}

#[test]
fn component_plan_reviews_both_missing_families_without_install_targets() {
    let fixture=tempfile::tempdir().unwrap();
    let root=fixture.path().canonicalize().unwrap();
    let snapshot=json!({"settings":{"runtimeRoot":root}});
    let cancel=AtomicBool::new(false);
    let (mut plan,targets)=discover_base(&snapshot,&cancel).unwrap();
    assert!(targets.is_empty());assert_eq!(plan["nativeApplySupported"],false);

    let (standard_row,standard_candidate)=release::tests::fixture();
    let cachyos_text=|text:&str| text.replace("nexus-runtime","nexus-runtime-cachyos").replace("runtime-11.0-","runtime-cachyos-11.0-");
    let cachyos_candidate=cachyos_text(std::str::from_utf8(&standard_candidate).unwrap()).into_bytes();
    let mut cachyos_row:Value=serde_json::from_str(&cachyos_text(&standard_row.to_string())).unwrap();
    cachyos_row["assets"][4]["size"]=json!(cachyos_candidate.len());
    let standard_tag=standard_row["tag_name"].as_str().unwrap().to_owned();
    let cachyos_tag=cachyos_row["tag_name"].as_str().unwrap().to_owned();
    let list=|row:Value| serde_json::to_vec(&json!([row])).unwrap();
    let mut metadata=std::collections::BTreeMap::new();
    for (repo,tag,row,candidate) in [
        ("domsvoboda/nexus-runtime",standard_tag.as_str(),standard_row,standard_candidate),
        ("domsvoboda/nexus-runtime-cachyos",cachyos_tag.as_str(),cachyos_row,cachyos_candidate),
    ] {
        metadata.insert(format!("https://api.github.com/repos/{repo}/releases?per_page=30"),list(row));
        metadata.insert(format!("https://github.com/{repo}/releases/download/{tag}/candidate.json"),candidate);
    }
    plan["initialRuntimeReviews"]=discover_initial_runtime_reviews(&root,&cancel,|url,limit| {
        let bytes=metadata.remove(url).expect("only release list and candidate metadata may be downloaded");
        assert!(bytes.len() as u64<=limit);
        Ok(bytes)
    }).unwrap();
    assert!(metadata.is_empty());
    let mut planner=Planner::default();
    planner.record_initial_runtime_reviews(Some(&root),&mut plan);
    assert!(plan.get("initialRuntimeReviews").is_none());
    let reviews=planner.reviews();
    for (family,tag) in [("nexus",standard_tag),("nexus-cachyos",cachyos_tag)] {
        let review=&reviews[family];
        assert_eq!(review["runtimeRoot"],json!(root));
        assert_eq!(review["available"]["version"],tag);
        assert_eq!(review["available"]["channel"],"stable");
        assert_eq!(review["allowPrerelease"],false);
        assert_eq!(review["installSupported"],true);
        assert_eq!(review["updateAvailable"],true);
        assert!(plan["items"].as_array().unwrap().iter().any(|row|row["id"]==format!("runtime-{family}")&&row["state"]=="skipped"));
    }
    let error=planner.approve_install(&snapshot,&[json!("nexus-cachyos"),reviews["nexus-cachyos"]["available"]["candidateSha256"].clone(),
        json!({"allowCachyos":false,"allowPrerelease":false})]).err().unwrap();
    assert!(error.to_string().contains("Explicit CachyOS selection"));
    assert!(root.read_dir().unwrap().next().is_none(),"discovery must not install or select either family");
}

#[test]
fn release_metadata_redirects_never_leave_the_original_github_asset_hosts() {
    let url=url::Url::parse("https://github.com/domsvoboda/nexus-runtime/releases/download/tag/candidate.json").unwrap();
    assert!(redirected(&url,"https://release-assets.githubusercontent.com/github-production-release-asset/id").is_ok());
    assert!(redirected(&url,"https://objects.githubusercontent.com/payload").is_ok());
    for bad in ["https://other.invalid/candidate.json","http://objects.githubusercontent.com/payload","https://name@objects.githubusercontent.com/payload","https://objects.githubusercontent.com:8443/payload","//github.com/not-a-release"] {
        assert!(redirected(&url,bad).is_err());
    }
}

#[test]
fn backend_check_does_not_replace_an_existing_batch_plan_or_depend_on_runtime_root() {
    let old = json!({"settings":{"runtimeRoot":"/fixture/old"}});
    let changed = json!({"settings":{"runtimeRoot":"/fixture/changed"}});
    let mut planner = Planner {
        last: Some((crate::core_runtime::configured_root(&old).ok(), json!({"id":"existing-runtime-plan"}))),
        ..Planner::default()
    };
    let job = Job {
        request:"backend-fixture".into(), root:None, kind:CheckKind::Backend,
        cancel:Arc::new(AtomicBool::new(false)),
        worker:Some(std::thread::spawn(||Ok((json!({"updateChannel":"unconfigured","parts":{"backend-cli":false}}),Vec::new())))),
    };
    let deadline=std::time::Instant::now()+Duration::from_secs(2);
    while !job.worker.as_ref().unwrap().is_finished() {
        assert!(std::time::Instant::now()<deadline);
        std::thread::yield_now();
    }
    planner.job=Some(job);
    let (id,result)=planner.poll(&changed).unwrap();
    assert_eq!(id,"backend-fixture");
    assert_eq!(result.unwrap()["parts"]["backend-cli"],false);
    assert_eq!(planner.status(&old)["plan"]["id"],"existing-runtime-plan");
}

#[test]
fn scoped_backend_review_is_separate_and_expires_before_apply() {
    let state=json!({"settings":{"runtimeRoot":"/fixture/runtime"}});
    let cancel=AtomicBool::new(false);
    let (review,targets)=backend_only_plan(Some("0.2.18"),&cancel,|_,_|Ok(b"[]".to_vec())).unwrap();
    assert!(targets.is_empty());
    assert_eq!(review["scope"],"backend");
    assert_eq!(review["items"].as_array().unwrap().len(),1);
    assert_eq!(review["items"][0]["id"],"backend");
    assert_eq!(review["nativeApplySupported"],false);
    let started=std::time::Instant::now();
    let mut planner=Planner {last:Some((crate::core_runtime::configured_root(&state).ok(),json!({"id":"all"}))),
        backend_plan:Some((started,review.clone())),..Planner::default()};
    assert_eq!(planner.status(&state)["plan"]["id"],"all");
    assert_eq!(planner.status(&state)["backend"]["plan"],review);
    let profile=Path::new("/never-used");
    assert!(planner.start_batch(profile,"wrong",&state,&[json!("other")],false).is_err());
    assert!(planner.start_batch(profile,"no-release",&state,&[review["id"].clone()],false).is_err());
    planner.backend_plan.as_mut().unwrap().0=started-Duration::from_secs(301);
    let error=planner.start_batch(profile,"expired",&state,&[review["id"].clone()],false).unwrap_err();
    assert!(error.to_string().contains("expired"));
    assert!(planner.status(&state)["backend"].is_null());
    assert!(!planner.applying());
}

#[test]
fn startup_component_discovery_projects_separate_backend_and_runtime_cards() {
    let root=Path::new("/fixture/runtime");
    let data=json!({"settings":{"runtimeRoot":root}});
    let backend=json!({"id":"backend","component":"backend","state":"ready","targetVersion":"0.2.22"});
    let ready=json!({"id":"runtime-nexus","component":"runtime","state":"ready","currentVersion":"old","targetVersion":"new","channel":"stable"});
    let deferred=json!({"id":"runtime-nexus-cachyos","component":"runtime","state":"deferred","currentVersion":"old-cachy","channel":"stable",
        "targetVersion":"new-cachy","targetCandidateSha256":"c".repeat(64),"reason":"Requires a newer SDK"});
    let created=chrono::Utc::now().to_rfc3339();
    let plan=json!({"id":"startup-fixture","createdAt":created,"nativeApplySupported":true,
        "items":[backend,ready,deferred],"backendReview":{"version":"0.2.22","sdk":"0.2.22","token":"b".repeat(64)}});
    let target=ApprovedRelease {family:"nexus",root:root.into(),tag:"new".into(),candidate_sha256:"a".repeat(64),
        prerelease:false,allow_prerelease:false,exact_channel:Some(false),active_pointer:Some("d".repeat(64))};
    let mut p=Planner::default();
    let reply=plan.clone();
    p.job=Some(Job{request:"startup-check".into(),root:Some(root.into()),kind:CheckKind::Batch,
        cancel:Arc::new(AtomicBool::new(false)),worker:Some(std::thread::spawn(move||Ok((reply,vec![target]))))});
    let deadline=std::time::Instant::now()+Duration::from_secs(2);
    while !p.ready(){assert!(std::time::Instant::now()<deadline);std::thread::yield_now();}
    let plan=p.poll(&data).unwrap().1.unwrap();
    assert_eq!(plan["id"],"startup-fixture");
    let view=p.status(&data);
    assert_eq!(view["plan"],plan);
    let backend_plan=&view["backend"]["plan"];
    assert_ne!(backend_plan["id"],plan["id"]);
    assert_eq!(backend_plan["scope"],"backend");
    assert_eq!(backend_plan["items"],json!([backend]));
    assert_eq!(backend_plan["backendReview"],plan["backendReview"]);
    let wrong=Path::new("/never-used");
    assert!(p.start_batch(wrong,"wrong",&data,&[backend_plan["id"].clone(),json!("runtime-nexus")],false).is_err());
    let reviews=p.reviews();
    assert_eq!(reviews["nexus"]["available"]["version"],"new");
    assert_eq!(reviews["nexus"]["compatible"],true);
    let cachy=&reviews["nexus-cachyos"];
    assert_eq!(cachy["available"]["version"],"new-cachy");
    assert_eq!(cachy["compatible"],false);assert_eq!(cachy["error"],"Requires a newer SDK");
    assert!(p.approve_install(&data,&[json!("nexus-cachyos"),json!("c".repeat(64)),json!({"allowCachyos":true,"allowPrerelease":false}),plan["id"].clone()]).is_err());
    assert!(p.approve_install(&data,&[json!("nexus-cachyos"),json!("c".repeat(64)),json!({"allowCachyos":true,"allowPrerelease":false})]).is_err());
    p.last.as_mut().unwrap().1["createdAt"]=(chrono::Utc::now()-chrono::Duration::minutes(6)).to_rfc3339().into();
    assert!(p.start_batch(wrong,"expired",&data,&[plan["id"].clone()],false).unwrap_err().to_string().contains("expired"));
    assert!(!p.applying());
    p.clear_batch_plan();
    assert!(p.status(&data)["backend"].is_null());

    let mut explicit=backend_plan.clone();explicit["id"]="explicit-backend".into();
    p.backend_plan=Some((std::time::Instant::now(),explicit.clone()));
    p.clear_batch_plan();
    p.job=Some(Job{request:"metadata-unavailable".into(),root:Some(root.into()),kind:CheckKind::Batch,
        cancel:Arc::new(AtomicBool::new(false)),worker:Some(std::thread::spawn(||Ok((json!({"id":"other-batch","nativeApplySupported":false,
            "items":[{"id":"backend","component":"backend","state":"deferred"}]}),Vec::new()))))});
    let deadline=std::time::Instant::now()+Duration::from_secs(2);
    while !p.ready(){assert!(std::time::Instant::now()<deadline);std::thread::yield_now();}
    assert!(p.poll(&data).unwrap().1.is_ok());
    assert_eq!(p.status(&data)["backend"]["plan"],explicit);
}
