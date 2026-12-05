use super::*;

#[test]
fn content_license_distinguishes_quota_from_http_501_and_ownership() {
    for (line, expected) in [
        (
            b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200".as_slice(),
            Failure::DeviceLimit,
        ),
        (
            b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-http 501",
            Failure::Http(501),
        ),
        (
            b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-not-entitled 200",
            Failure::NotEntitled,
        ),
        (
            b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-http 401",
            Failure::Http(401),
        ),
    ] {
        assert_eq!(record(line), Some(Some(expected)));
    }
    assert!(Failure::DeviceLimit
        .to_string()
        .contains("https://account.microsoft.com/devices/content"));
    assert!(Failure::Http(501)
        .to_string()
        .contains("server error (HTTP 501)"));
    assert!(Failure::NotEntitled
        .to_string()
        .contains("purchased edition"));
    for malformed in [
        b"Error: NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200".as_slice(),
        b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 501",
        b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200 private@example.invalid",
        b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-http 0501",
        b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-fabricated 200",
        b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200\nother",
    ] {
        assert_eq!(record(malformed), None);
    }
}

#[test]
fn content_license_framing_ignores_partial_overlong_and_superseded_output() {
    let mut pipe = Pipe::default();
    let quota = b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200";
    pipe.consume(&quota[..37]);
    assert_eq!(pipe.trail.failure(), None);
    pipe.consume(&quota[37..]);
    pipe.consume(b"\r\nprivate@example.invalid t=NEVER_SHOW\n");
    assert_eq!(pipe.trail.failure(), Some(Failure::DeviceLimit));
    pipe.consume(
        b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-parsed 200\nLater extraction failure\n",
    );
    assert_eq!(pipe.trail.failure(), None);
    pipe.consume(&vec![b'x'; 65_536]);
    pipe.consume(quota);
    pipe.consume(b"\n");
    assert_eq!(pipe.trail.failure(), None);
    pipe.consume(quota);
    pipe.finish();
    assert_eq!(pipe.trail.failure(), Some(Failure::DeviceLimit));
    pipe.consume(&b"noise\n".repeat((TAIL_LINES - 1) as usize));
    assert_eq!(pipe.trail.failure(), Some(Failure::DeviceLimit));
    pipe.consume(b"noise\n");
    assert_eq!(pipe.trail.failure(), None);
    pipe.consume(b"NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-request 0\nNEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-cache-used 0\n");
    assert_eq!(pipe.trail.failure(), None);
}

#[test]
fn transfer_diagnostics_report_the_stage_without_raw_backend_text() {
    let mut pipe=Pipe::default();
    pipe.consume(b"NEXUS_TRANSFER_DIAGNOSTIC_V1 metadata-http 403\n");
    assert_eq!(pipe.trail.failure(), Some(Failure::DownloadHttp(403)));
    pipe.consume(b"NEXUS_TRANSFER_DIAGNOSTIC_V1 metadata-invalid 0\n");
    assert_eq!(pipe.trail.failure(), Some(Failure::PackageMetadata));
    pipe.consume(b"NEXUS_TRANSFER_DIAGNOSTIC_V1 transfer-io 0 private-token\n");
    assert_eq!(pipe.trail.failure(), Some(Failure::PackageMetadata));
    pipe.consume(b"NEXUS_TRANSFER_DIAGNOSTIC_V1 msixvc2-unsupported 403\n");
    assert_eq!(pipe.trail.failure(), Some(Failure::PackageMetadata));
    pipe.consume(b"NEXUS_TRANSFER_DIAGNOSTIC_V1 msixvc2-unsupported 0\n");
    let failure = pipe.trail.failure().unwrap();
    assert_eq!(failure, Failure::Msixvc2Unsupported);
    assert!(failure.to_string().contains("cannot install or update it yet"));
}
