use super::*;
use std::{io::Read,net::TcpListener};

#[test]
fn connectivity_classifies_interface_and_parallel_host_observations() {
    fn unexpected(_: &str,_:Instant)->bool {panic!("No host may be probed without a network interface")}
    fn reachable(host:&str,_:Instant)->bool {host=="xsts.auth.xboxlive.com"}
    fn unavailable(_: &str,_:Instant)->bool {false}
    assert_eq!(HOSTS,["login.live.com","xsts.auth.xboxlive.com"]);
    assert_eq!(sample(Ok(false),PROBE,unexpected),Verdict::NoInterface);
    assert_eq!(sample(Ok(true),PROBE,reachable),Verdict::Online);
    assert_eq!(sample(Err(io::Error::other("no interface data")),PROBE,reachable),Verdict::Online);
    assert_eq!(sample(Ok(true),PROBE,unavailable),Verdict::Unreachable);
    fn blocked(_: &str,_:Instant)->bool {std::thread::sleep(Duration::from_secs(1));false}
    let now=Instant::now();
    assert_eq!(sample(Ok(true),Duration::from_millis(25),blocked),Verdict::Unreachable);
    assert!(now.elapsed()<Duration::from_millis(700),"Stalled DNS/path workers must not hold the verdict");
}

#[test]
fn connectivity_tcp_probe_sends_no_payload_and_checks_other_addresses() {
    let dead=TcpListener::bind("127.0.0.1:0").unwrap();let refused=dead.local_addr().unwrap();
    let live=TcpListener::bind("127.0.0.1:0").unwrap();let ready=live.local_addr().unwrap();drop(dead);
    let seen=std::thread::spawn(move||{
        let (mut peer,_)=live.accept().unwrap();peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut contents=Vec::new();peer.read_to_end(&mut contents).unwrap();contents
    });
    assert!(!socket_connect([refused],Instant::now()+PROBE));
    assert!(socket_connect([refused,ready],Instant::now()+PROBE));
    assert!(seen.join().unwrap().is_empty());
    assert!(!socket_connect([ready],Instant::now()));
}

#[test]
fn connectivity_launch_uses_known_offline_but_rechecks_a_stale_observation() {
    fn online()->io::Result<Child> {Command::new("/usr/bin/true").spawn()}
    let monitor=Monitor{state:Mutex::new(State::default()),launch_probe:online};
    let cancel=AtomicBool::new(false);
    monitor.state.lock().unwrap().observe(Verdict::NoInterface,Instant::now());
    assert_eq!(monitor.tick()["state"],"offline");
    assert_eq!(monitor.launch_network(&cancel).unwrap(),LaunchNetwork::Offline);
    assert!(monitor.state.lock().unwrap().pending.is_none());
    monitor.state.lock().unwrap().observe(Verdict::NoInterface,Instant::now()-FRESH-Duration::from_secs(1));
    assert_eq!(monitor.launch_network(&cancel).unwrap(),LaunchNetwork::Online);
    assert_eq!(monitor.tick()["state"],"online");
    cancel.store(true,Ordering::Release);
    assert_eq!(monitor.launch_network(&cancel).unwrap_err().kind(),io::ErrorKind::Interrupted);
    eprintln!("[connectivity-launch] fresh-offline-selected=true stale-checked-again=true recovered-online-clears-block=true");
}

#[test]
fn connectivity_monitor_owns_one_helper_and_reaps_it_on_watchdog() {
    fn hung()->io::Result<Child> {Command::new("/usr/bin/sleep").arg("20").spawn()}
    let monitor=Monitor{state:Mutex::new(State::default()),launch_probe:hung};
    assert_eq!(monitor.tick()["state"],"unknown");
    let first=monitor.state.lock().unwrap().pending.as_ref().unwrap().child.id();
    monitor.tick();
    {
        let mut state=monitor.state.lock().unwrap();let pending=state.pending.as_mut().unwrap();
        assert_eq!(pending.child.id(),first);pending.deadline=Instant::now();
    }
    let after=monitor.tick();assert_eq!(after["state"],"unknown");assert!(after["checkedAt"].is_string());
    assert!(monitor.state.lock().unwrap().pending.is_none());
    assert!(!std::path::Path::new(&format!("/proc/{first}")).exists());
    fn cannot_spawn()->io::Result<Child> {Err(io::Error::other("Probe infrastructure unavailable"))}
    let unknown=Monitor{state:Mutex::new(State::default()),launch_probe:cannot_spawn};
    assert_eq!(unknown.launch_network(&AtomicBool::new(false)).unwrap(),LaunchNetwork::Unknown);
}
