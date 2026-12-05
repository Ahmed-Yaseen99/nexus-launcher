//! Bounded native artwork cache.
//!
//! Sources are the real URLs the companion puts in a snapshot / catalog reply
//! (Store poster/hero art, gamerpics as `data:` images). Nothing is generated
//! or substituted: an entry is either the decoded real image or an honest
//! placeholder because that URL failed.
//!
//! Rules implemented here:
//!  * four workers, one bounded queue and a bounded number of live entries;
//!  * HTTPS only, host must pass the allowlist including any redirect target;
//!    no URL userinfo, alternate ports or local hosts;
//!  * a hard byte cap enforced while the body streams in (never after);
//!  * dimensions checked through the image crate's header-only reader and a
//!    memory limit set on the decoder BEFORE the full buffer is allocated;
//!  * `data:` images are size-checked on the encoded length before base64
//!    decoding;
//!  * full-URL keys, no query strings in logs, no tokens/account material;
//!  * a bounded, URL-only per-slot memory keeps the artwork a card already
//!    displays while its preferred source changes, so it never blinks to the
//!    placeholder, and reuse stays inside one account/market scope;
//!  * fetched pixels are uploaded once and shared; the UI thread only sends
//!    work and drains finished textures, so it never blocks on the network.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use slint::Image;

/// Hard limits (bytes are for the encoded response, pixels for the decode).
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_EDGE: u32 = 4096;
/// Live textures are bounded by PIXEL budget, not just a count: 256 × 4096² RGBA
/// would be gigabytes. 48 Mpx ≈ 192 MB of RGBA, enough for every visible poster
/// at display size because textures are downscaled before upload.
const MAX_ENTRIES: usize = 256;
const MAX_TOTAL_PIXELS: u64 = 48 * 1024 * 1024;
/// Decoded artwork sources are downscaled to this long edge. The hero's
/// derived texture uses a denser mask but shares the same total pixel budget.
const TEXTURE_EDGE: u32 = 1024;
const DETAIL_HERO_MASK_EDGE: u32 = 1792;
const MAX_PENDING: usize = 24;
const MAX_FAILURES: usize = 256;
/// Card slots that may remember the ready source they display.
const MAX_SLOTS: usize = 256;
/// A slot remembers short public sources only; inline data: covers are never
/// kept as extra keys.
const MAX_SLOT_URL: usize = 2048;
/// A failed URL is not retried before this TTL.
const RETRY_TTL: Duration = Duration::from_secs(300);
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const THUMB_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Known Microsoft Store image hosts. The public CatalogService returns images
/// from these CDNs; anything else is refused rather than fetched.
const ALLOWED_HOSTS: &[&str] = &[
    "store-images.s-microsoft.com",
    "store-images.microsoft.com",
    "displaycatalog.mp.microsoft.com",
    "images-eds-ssl.xboxlive.com",
    "images-eds.xboxlive.com",
    "xboxliveimages.xboxlive.com",
    "gamerpic.xboxlive.com",
    "avatar-ssl.xboxlive.com",
    "xboxavatargamerpic.azureedge.net",
    "images-assets-ssl.xboxlive.com",
    "catalog.s-microsoft.com",
];

enum State {
    Pending,
    Ready(Image),
    Failed { at: Instant },
}

pub struct Artwork {
    /// url -> texture (ready), failed marker, or absent (not requested yet).
    entries: HashMap<String, State>,
    // Includes queued, active and finished-but-not-yet-drained work.
    outstanding: usize,
    deferred: bool,
    requests: Sender<Request>,
    priority: Sender<Request>,
    profile: Option<std::path::PathBuf>,
    results: Receiver<(String, Result<(u32, u32, Vec<u8>), ()>)>,
    /// LRU ordering of ready entries with their pixel cost.
    order: Vec<(String, u64)>,
    total_pixels: u64,
    /// Card slot -> the ready source it displays. Only short URLs are stored;
    /// the texture itself stays owned by the bounded LRU above.
    slots: HashMap<String, SlotArt>,
    /// FIFO order of `slots`, so the cap evicts one entry only.
    slot_order: VecDeque<String>,
}

/// Artwork a card slot last displayed. Valid only inside one account/market
/// scope, so a scope change can never reuse another account's or market's art.
struct SlotArt {
    scope: String,
    url: String,
}

struct Request {
    url: String,
    recent_profile: Option<std::path::PathBuf>,
    shelf_profile: Option<std::path::PathBuf>,
}

impl Artwork {
    pub fn new() -> Artwork {
        let (requests, queue) = mpsc::channel::<Request>();
        let (priority, urgent) = mpsc::channel::<Request>();
        let urgent=Arc::new(Mutex::new(urgent));
        let (results_tx, results) = mpsc::channel::<(String, Result<(u32, u32, Vec<u8>), ()>)>();
        let queue=std::sync::Arc::new(std::sync::Mutex::new(queue));
        let sources=Arc::new(Sources::default());
        for index in 0..6{
            let queue=if index<2 {urgent.clone()}else{queue.clone()};let results_tx=results_tx.clone();let sources=sources.clone();
            std::thread::Builder::new().name(format!("nexus-artwork-{index}")).spawn(move||worker(queue,results_tx,sources)).expect("artwork worker");
        }
        Artwork {
            entries: HashMap::new(),
            outstanding: 0,
            deferred: false,
            requests,
            priority,
            profile:None,
            results,
            order: Vec::new(),
            total_pixels: 0,
            slots: HashMap::new(),
            slot_order: VecDeque::new(),
        }
    }

    /// Registers a URL for background loading. Returns the texture when it is
    /// already available; a pending or failed URL returns `None`.
    pub(crate) fn set_cache_profile(&mut self,profile:&std::path::Path) {self.profile=Some(profile.into());}
    pub(crate) fn request_recent(&mut self,url:&str)->Option<Image> {self.request_inner(url,true,false)}
    pub(crate) fn request_shelf(&mut self,url:&str)->Option<Image> {self.request_inner(url,false,true)}
    pub(crate) fn request_gallery(&mut self, url: &str, full: bool) -> Option<Image> {
        let variant = if full { "nexus-gallery-view:" } else { "nexus-gallery-thumb:" };
        self.request(&format!("{variant}{url}"))
    }
    pub(crate) fn request_detail_hero(&mut self, url: &str, aspect: i32) -> Option<Image> {
        // A resize can reuse the previous crop of this exact image while the
        // new quarter-step aspect ratio is being rendered in a worker.
        let key = format!("nexus-detail-hero:{}:{url}", aspect.clamp(4, 28));
        self.slot_art("detail-hero", url, Some(&key), false)
    }
    pub fn request(&mut self, url: &str) -> Option<Image> {self.request_inner(url,false,false)}
    fn request_inner(&mut self,url:&str,recent:bool,shelf:bool)->Option<Image> {
        match self.entries.get(url) {
            Some(State::Ready(image)) => {let image=image.clone();self.touch(url);return Some(image);},
            Some(State::Pending) => return None,
            Some(State::Failed { at }) if at.elapsed() < RETRY_TTL => return None,
            _ => {}
        }
        let capacity=MAX_PENDING+if recent {4}else{0};
        if self.outstanding >= capacity {
            self.deferred = true;
        } else if (if recent {&self.priority}else{&self.requests})
            .send(Request {
                url: url.to_owned(),
                recent_profile: if recent {self.profile.clone()}else{None},
                shelf_profile: if shelf {self.profile.clone()}else{None},
            })
            .is_ok()
        {
            self.entries.insert(url.to_owned(), State::Pending);
            self.outstanding += 1;
        }
        None
    }

    /// Drain bounded results. Repaint also on failure when a visible request
    /// was deferred, so a batch of bad images cannot stall the next batch.
    pub fn poll(&mut self) -> bool {
        let mut completed = false;
        let mut changed = false;
        for _ in 0..16 {
            match self.results.try_recv() {
                Ok((url, outcome)) => {
                    if outcome.is_err() {
                        eprintln!(
                            "[nexus-artwork] decode/fetch failed for host {}",
                            host_of(&url)
                        );
                    } else {
                        eprintln!("[nexus-artwork] ready {}", host_of(&url));
                    }
                    self.outstanding -= 1;
                    completed = true;
                    match outcome {
                        // Uploading the texture happens here, on the UI thread,
                        // from a Send buffer: the worker never touches Slint.
                        Ok((width, height, pixels)) => {
                            let buffer =
                                slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                                    &pixels, width, height,
                                );
                            let cost = width as u64 * height as u64;
                            changed = true;
                            self.order.push((url.clone(), cost));
                            self.total_pixels += cost;
                            self.entries
                                .insert(url, State::Ready(Image::from_rgba8(buffer)));
                            self.enforce_lru();
                        }
                        Err(()) => {
                            self.entries
                                .insert(url, State::Failed { at: Instant::now() });
                            self.prune_failures();
                        }
                    }
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        let freed_slot = completed && std::mem::take(&mut self.deferred);
        changed || freed_slot
    }

    /// Texture for a URL without queuing a fetch (used by paints that only
    /// display what is already decoded).
    pub fn peek(&mut self, url: &str) -> Option<Image> {
        let image=match self.entries.get(url){Some(State::Ready(image))=>Some(image.clone()),_=>None};
        if image.is_some(){self.touch(url);}image
    }
    fn touch(&mut self,url:&str){if let Some(index)=self.order.iter().position(|(key,_)|key==url){let entry=self.order.remove(index);self.order.push(entry);}}

    /// Texture a card slot should display for its preferred artwork source.
    /// A slot that already showed a ready texture keeps it while a changed
    /// preferred source is still loading, or when the new source failed, so a
    /// visible card never blinks to the placeholder. `slot` names the card and
    /// `scope` its account/market: neither another card nor another account or
    /// market can supply that fallback. `shelf` routes eligible thumbnails
    /// through the existing persistent shelf cache with the unchanged key.
    pub(crate) fn slot_art(&mut self, slot: &str, scope: &str, url: Option<&str>, shelf: bool) -> Option<Image> {
        if let Some(url) = url.filter(|url| !url.is_empty()) {
            let ready = if shelf { self.request_shelf(url) } else { self.request(url) };
            if let Some(image) = ready {
                self.remember_slot(slot, scope, url);
                return Some(image);
            }
        }
        let previous = self.slots.get(slot).filter(|shown| shown.scope == scope)?.url.clone();
        self.peek(&previous)
    }

    /// Same selection without queueing any fetch: rows outside the viewport
    /// only display artwork that is already decoded.
    pub(crate) fn slot_peek(&mut self, slot: &str, scope: &str, url: Option<&str>) -> Option<Image> {
        if let Some(url) = url.filter(|url| !url.is_empty()) {
            if let Some(image) = self.peek(url) {
                self.remember_slot(slot, scope, url);
                return Some(image);
            }
        }
        let previous = self.slots.get(slot).filter(|shown| shown.scope == scope)?.url.clone();
        self.peek(&previous)
    }

    /// Remembers one displayed source per card slot: bounded short URLs, one
    /// eviction per new slot at the cap, and no texture of its own.
    fn remember_slot(&mut self, slot: &str, scope: &str, url: &str) {
        if url.len() > MAX_SLOT_URL { return; }
        if self.slots.get(slot).is_some_and(|shown| shown.scope == scope && shown.url == url) { return; }
        if let Some(index) = self.slot_order.iter().position(|key| key.as_str() == slot) {
            self.slot_order.remove(index);
        } else if self.slots.len() >= MAX_SLOTS {
            if let Some(oldest) = self.slot_order.pop_front() { self.slots.remove(&oldest); }
        }
        self.slot_order.push_back(slot.to_owned());
        self.slots.insert(slot.to_owned(), SlotArt { scope: scope.to_owned(), url: url.to_owned() });
    }

    fn prune_failures(&mut self) {
        let mut count = 0;
        let oldest = self
            .entries
            .iter()
            .filter_map(|(url, state)| match state {
                State::Failed { at } => {
                    count += 1;
                    Some((url, *at))
                }
                _ => None,
            })
            .min_by_key(|(_, at)| *at);
        if count > MAX_FAILURES {
            if let Some((url, _)) = oldest {
                let url = url.clone();
                self.entries.remove(&url);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn insert_fixture(&mut self, key: String, image: Image) {
        self.entries.insert(key, State::Ready(image));
    }

    pub fn ready_count(&self) -> usize {
        self.entries
            .values()
            .filter(|state| matches!(state, State::Ready(_)))
            .count()
    }

    fn enforce_lru(&mut self) {
        while self.order.len() > MAX_ENTRIES || self.total_pixels > MAX_TOTAL_PIXELS {
            let Some((oldest, cost)) = self.order.first().cloned() else {
                break;
            };
            self.order.remove(0);
            self.total_pixels = self.total_pixels.saturating_sub(cost);
            self.entries.remove(&oldest);
        }
    }
}

type Pixels = (u32, u32, Vec<u8>);
// Only public Store art, no Xbox avatar or inline data. A source is shared
// while in flight and stays briefly warm for other size/blur variants.
#[derive(Default)]
struct Sources {
    entries: Mutex<HashMap<String, Option<(Instant, Option<Arc<Pixels>>) >>>,
    ready: Condvar,
}
impl Sources {
    fn public(url:&str)->bool {
        url.len()<=4096 && is_store_art(url)
    }
    fn get(&self,url:&str,fetch:impl FnOnce()->Result<Pixels,()>)->Result<Arc<Pixels>,()> {
        if !Self::public(url){return fetch().map(Arc::new);}
        let mut entries=self.entries.lock().map_err(|_|())?;
        loop {
            match entries.get(url) {
                Some(None)=>entries=self.ready.wait(entries).map_err(|_|())?,
                Some(Some((at,result))) if at.elapsed()<Duration::from_secs(if result.is_some(){120}else{5})=>{
                    return result.clone().ok_or(());
                }
                _=>{entries.insert(url.to_owned(),None);break;}
            }
        }
        drop(entries);
        let result=fetch().map(Arc::new);
        let mut entries=self.entries.lock().map_err(|_|())?;
        entries.insert(url.to_owned(),Some((Instant::now(),result.as_ref().ok().cloned())));
        let mut ready:Vec<_>=entries.iter().filter_map(|(key,v)|Some((key.clone(),v.as_ref()?.0))).collect();
        ready.sort_by_key(|(_,stamp)|*stamp);
        // At most 12 × 1024² RGBA source pixels plus the existing texture budget.
        let excess=ready.len().saturating_sub(12);
        for (old,_) in ready.into_iter().take(excess){entries.remove(&old);}
        self.ready.notify_all();
        result
    }
}

#[cfg(test)]
#[test]
fn loading_speed_store_artwork_variants_share_one_fetch_and_decode() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const URL: &str="https://store-images.s-microsoft.com/image/public-cover";
    let sources=Sources::default();
    let fetches=AtomicUsize::new(0);
    let start=std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        for prefix in ["","nexus-thumb:","nexus-blur:"] {
            let (sources,fetches,start)=(&sources,&fetches,&start);
            scope.spawn(move||{
                start.wait();
                assert!(load_with(&format!("{prefix}{URL}"),&|url|sources.get(url,||{
                    fetches.fetch_add(1,Ordering::SeqCst);
                    Ok((4,8,vec![255;4*8*4]))
                })).is_ok());
            });
        }
    });
    assert_eq!(fetches.load(Ordering::SeqCst),1);
    assert!(!Sources::public("https://gamerpic.xboxlive.com/profile"));
    assert!(!Sources::public("data:image/png;base64,example"));
    assert!(!Sources::public("https://user@store-images.s-microsoft.com/image/example"));
}

pub(crate) fn is_store_art(url:&str)->bool {
    is_allowed(url) && url::Url::parse(url).ok().is_some_and(|u|
        matches!(u.host_str(),Some("store-images.s-microsoft.com"|"store-images.microsoft.com")))
}
pub(crate) fn warm_art_url(url:&str)->bool {
    url.len()<=2048 && is_allowed(url) && url::Url::parse(url).ok().is_some_and(|url| {
        let store=is_store_art(url.as_str());
        let title_cdn=matches!(url.host_str(),Some("images-eds-ssl.xboxlive.com"|"images-eds.xboxlive.com"|"images-assets-ssl.xboxlive.com"));
        (store || title_cdn) && url.fragment().is_none() && (url.query().is_none() || (store &&
            url.query_pairs().all(|(k,v)|matches!(k.as_ref(),"w"|"h"|"q") && v.len()<=5 && v.bytes().all(|b|b.is_ascii_digit()))))
    })
}
fn cached_pixels(profile:&std::path::Path,kind:&str,key:&str,slots:u8,edge:u32,fetch:impl FnOnce()->Result<Arc<Pixels>,()>)->Result<Arc<Pixels>,()> {
    let cap=8+4*edge as usize*edge as usize;
    if let Some(raw)=crate::surface_cache::read(profile,kind,key,slots,cap,Duration::from_secs(7*24*60*60)) {
        let (width,height)= (u32::from_le_bytes(raw.get(..4).and_then(|v|v.try_into().ok()).unwrap_or([0;4])),
            u32::from_le_bytes(raw.get(4..8).and_then(|v|v.try_into().ok()).unwrap_or([0;4])));
        if (1..=edge).contains(&width)&&(1..=edge).contains(&height)&&raw.len()==8+(width*height*4) as usize {
            return Ok(Arc::new((width,height,raw[8..].to_vec())));
        }
    }
    let result=fetch()?;
    if result.2.len() <= cap-8 {
        let mut raw=Vec::with_capacity(8+result.2.len());raw.extend_from_slice(&result.0.to_le_bytes());raw.extend_from_slice(&result.1.to_le_bytes());
        raw.extend_from_slice(&result.2);
        let _=crate::surface_cache::write(profile,kind,key,slots,&raw);
    }
    Ok(result)
}

#[cfg(test)]
#[test]
fn scaled_store_thumb_only_changes_untransformed_public_store_images() {
    let url="https://store-images.s-microsoft.com/image/example";
    assert_eq!(scaled_store_thumb(url).as_deref(),Some("https://store-images.s-microsoft.com/image/example?w=384"));
    for original in ["https://store-images.s-microsoft.com/image/example?w=960", "https://store-images.s-microsoft.com/image/example#part", "https://store-images.s-microsoft.com/assets/image", "https://gamerpic.xboxlive.com/image/example", "http://store-images.s-microsoft.com/image/example"] {
        assert!(scaled_store_thumb(original).is_none());
    }
}

#[cfg(test)]
#[test]
fn game_detail_gallery_requests_bounded_store_renditions_before_original() {
    use std::cell::RefCell;

    const SOURCE: &str = "https://store-images.s-microsoft.com/image/8k-screenshot";
    for (variant, width) in [("nexus-gallery-thumb:", 384), ("nexus-gallery-view:", 1024)] {
        let expected = format!("{SOURCE}?w={width}");
        let requests = RefCell::new(Vec::new());
        let result = load_with(&format!("{variant}{SOURCE}"), &|url| {
            requests.borrow_mut().push(url.to_owned());
            assert_eq!(url, expected);
            // The original would exceed the 4096 limit; the Store rendition fits.
            Ok(Arc::new((width, 216, vec![255; width as usize * 216 * 4])))
        }).unwrap();
        assert_eq!((result.0, result.1), (width, 216));
        assert_eq!(*requests.borrow(), [expected]);
    }

    let requests = RefCell::new(Vec::new());
    load_with(&format!("nexus-gallery-thumb:{SOURCE}"), &|url| {
        requests.borrow_mut().push(url.to_owned());
        if url == SOURCE { Ok(Arc::new((2, 1, vec![255; 8]))) } else { Err(()) }
    }).unwrap();
    assert_eq!(*requests.borrow(), [format!("{SOURCE}?w=384"), SOURCE.to_owned()]);
    assert!(scaled_store_image(&format!("{SOURCE}?already=scaled"), 1024).is_none());
}

#[cfg(test)]
#[test]
fn detail_hero_feathers_round_corners_and_blends_bottom_without_dimmed_edges() {
    let source = (24,12,[229,215,201,255].repeat(24*12));
    for aspect in [4,8,14,25,28] {
        let (w,h,pixels)=feather_detail_hero(&source,aspect).unwrap();
        assert!(w*h<=1280*1280,"the denser mask must have a bounded pixel cost");
        if aspect>=10 {assert!(w>=1460,"the wide mask should not be upscaled on a standard-density display");}
        let at=|x:u32,y:u32| pixels[((y*w+x)*4) as usize+3];
        assert_eq!(at(0,0),0);assert_eq!(at(w/2,0),0);assert_eq!(at(w-1,h/2),0);
        assert_eq!(at(w/2,h/2),255);assert_eq!(at(w/2,h-1),0);
        assert!((1..255).contains(&at(w/2,h-h/45)),"bottom has a genuine alpha fade");
        assert_eq!(at(w/2,h-h/16),255,"the fade stays near the very bottom");
        assert_eq!(at(w/2,h/32),255,"the upper edge becomes solid quickly");
        let t=(h/60).max(1);
        assert!(at(t,t)<at(w/2,t),"rounded corner contributes less art than a straight edge");
    }
    let panorama = (1,1024,[40,90,120,255].repeat(1024));
    assert_eq!(feather_detail_hero(&panorama,28).unwrap().0,DETAIL_HERO_MASK_EDGE);
    assert!(load_with("nexus-detail-hero:99:https://unused.invalid/",&|_|panic!("reject unbounded crop before fetching")).is_err());
}

/// Ask the Store CDN for a thumbnail instead of decoding the full poster.
/// Do not rewrite opaque URLs, third-party sources or existing CDN transforms.
fn scaled_store_thumb(url: &str) -> Option<String> {
    scaled_store_image(url, 384)
}

fn scaled_store_image(url: &str, width: u32) -> Option<String> {
    let query = format!("w={width}");
    if url.len() + 1 + query.len() > 2048 || !is_store_art(url) { return None; }
    let mut url = url::Url::parse(url).ok()?;
    if !url.path().starts_with("/image/") || url.query().is_some() || url.fragment().is_some() { return None; }
    url.set_query(Some(&query));
    Some(url.to_string())
}

fn worker(queue: Arc<Mutex<Receiver<Request>>>, results: Sender<(String, Result<Pixels, ()>)>, sources:Arc<Sources>) {
    loop {
        let request=queue.lock().ok().and_then(|q|q.recv().ok());
        let Some(request)=request else{return;};
        let load=||load_with(&request.url,&|url| {
            let fetch=|| {
                if request.shelf_profile.is_some() && request.url.starts_with("nexus-thumb:") {
                    if let Some(scaled) = scaled_store_thumb(url) {
                        if let Ok(image) = sources.get(&scaled, ||load_source_with_timeout(&scaled, THUMB_FETCH_TIMEOUT)) { return Ok(image); }
                    }
                }
                sources.get(url,||load_source(url))
            };
            match request.recent_profile.as_deref(){Some(profile) if warm_art_url(url)=>cached_pixels(profile,"art",url,24,TEXTURE_EDGE,fetch),_=>fetch()}
        });
        let outcome=match (request.shelf_profile.as_deref(),request.url.strip_prefix("nexus-thumb:")) {
            (Some(profile),Some(url)) if warm_art_url(url)=>cached_pixels(profile,"shelf-art",url,64,384,||load().map(Arc::new)).map(Arc::unwrap_or_clone),
            _=>load(),
        };
        if results.send((request.url, outcome)).is_err() {
            return;
        }
    }
}

/// Decodes one artwork URL. Errors carry no URL content (no path/query logs).
#[cfg(test)]
fn load(url:&str)->Result<Pixels,()> {load_with(url,&|url|load_source(url).map(Arc::new))}
/// Crop for the banner before feathering. Opacity is baked independently of
/// the scrims so the art can blend with the real backdrop on every renderer.
pub(crate) fn feather_detail_hero(source: &Pixels, aspect: u32) -> Result<Pixels, ()> {
    let aspect = aspect.clamp(4, 28);
    let width = if aspect >= 10 { DETAIL_HERO_MASK_EDGE } else { 1280 };
    let height = (width * 4 + aspect / 2) / aspect;
    let (sw,sh) = (source.0, source.1);
    if sw==0 || sh==0 {return Err(());}
    let raw = image::RgbaImage::from_raw(sw, sh, source.2.clone()).ok_or(())?;
    let (cw,ch) = if u64::from(sw)*u64::from(height)>u64::from(sh)*u64::from(width) {
        (((u64::from(sh)*u64::from(width)/u64::from(height)) as u32).max(1),sh)
    } else {
        (sw,((u64::from(sw)*u64::from(height)/u64::from(width)) as u32).max(1))
    };
    // Crop before resizing so very tall source art cannot allocate a giant
    // intermediate image just to discard almost all of it afterwards.
    let crop=image::imageops::crop_imm(&raw,(sw-cw)/2,(sh-ch)/2,cw,ch);
    let mut image=image::imageops::resize(&*crop,width,height,image::imageops::FilterType::CatmullRom);
    let (w,h) = (width as f32, height as f32);
    let radius = h * 0.055;
    let feather = (h * 0.014).clamp(2.5, 6.0);
    let smooth = |v: f32| { let n = v.clamp(0.0, 1.0); n*n*(3.0-2.0*n) };
    // Compute the curved distance only at the four corners, not for each pixel
    // of the denser surface. The source still comes from the same cached decode.
    let columns: Vec<_> = (0..width).map(|x| {
        let x=x as f32+0.5;
        (x.min(w-x), 1.0 - 0.88 * (1.0 - x/(w*0.92)).max(0.0))
    }).collect();
    for (y,row) in image.enumerate_rows_mut() {
        let y = y as f32 + 0.5;
        let ey = y.min(h-y);
        let bottom = smooth((h-y-0.8)/(h*0.044));
        let lower = 0.86 * smooth((y/h-0.32)/0.68);
        for ((_,_,px), &(ex,horizontal_light)) in row.zip(&columns) {
            let inside = if ex < radius && ey < radius {radius-(radius-ex).hypot(radius-ey)} else {ex.min(ey)};
            let edge = smooth((inside-0.8)/feather);
            let art = horizontal_light * (1.0-lower);
            for (i,dark) in [17.0,21.0,26.0].into_iter().enumerate() {
                px.0[i] = (f32::from(px.0[i])*art + dark*(1.0-art)).round() as u8;
            }
            px.0[3] = (f32::from(px.0[3])*edge*bottom).round() as u8;
        }
    }
    Ok((width,height,image.into_raw()))
}

fn load_with(url: &str, fetch:&impl Fn(&str)->Result<Arc<Pixels>,()>) -> Result<Pixels, ()> {
    if let Some((aspect, source)) = url.strip_prefix("nexus-detail-hero:").and_then(|value|value.split_once(':')) {
        let aspect:u32 = aspect.parse().ok().filter(|n|(4..=28).contains(n)).ok_or(())?;
        return feather_detail_hero(fetch(source)?.as_ref(), aspect);
    }
    if let Some((source, edge)) = url.strip_prefix("nexus-gallery-thumb:").map(|source| (source, 384))
        .or_else(|| url.strip_prefix("nexus-gallery-view:").map(|source| (source, TEXTURE_EDGE)))
    {
        // Screenshots can be 8K even when posters are not. Fetch the Store's
        // exact resized screenshot first, without relaxing the decode limits.
        let resized = scaled_store_image(source, edge).and_then(|url| fetch(&url).ok());
        let (w, h, pixels) = Arc::unwrap_or_clone(match resized {
            Some(pixels) => pixels,
            None => fetch(source)?,
        });
        if w <= edge && h <= edge { return Ok((w, h, pixels)); }
        let image = image::RgbaImage::from_raw(w, h, pixels).ok_or(())?;
        let image = image::DynamicImage::ImageRgba8(image).resize(edge, edge, image::imageops::FilterType::Triangle).to_rgba8();
        return Ok((image.width(), image.height(), image.into_raw()));
    }
    if let Some(source)=url.strip_prefix("nexus-blur:"){
        let (w,h,pixels)=(*fetch(source)?).clone();
        let image=image::RgbaImage::from_raw(w,h,pixels).ok_or(())?;
        let image=image::DynamicImage::ImageRgba8(image).resize(640,640,image::imageops::FilterType::Triangle).blur(16.0).to_rgba8();
        return Ok((image.width(),image.height(),image.into_raw()));
    }
    if let Some(source)=url.strip_prefix("nexus-thumb:"){
        let (w,h,pixels)=load_with(source,fetch)?;
        if w<=384&&h<=384{return Ok((w,h,pixels));}
        let image=image::RgbaImage::from_raw(w,h,pixels).ok_or(())?;
        let image=image::DynamicImage::ImageRgba8(image).resize(384,384,image::imageops::FilterType::Triangle).to_rgba8();
        return Ok((image.width(),image.height(),image.into_raw()));
    }
    let Some(source) = url.strip_prefix("nexus-avatar:") else {
        return fetch(url).map(|image|Arc::unwrap_or_clone(image));
    };
    let image=fetch(source)?;
    let (width,height,pixels)=(image.0,image.1,&image.2);
    let side = width.min(height);
    let left = (width - side) / 2;
    let top = (height - side) / 2;
    let mut rounded = vec![0u8; side as usize * side as usize * 4];
    let radius = side as f32 / 2.0;
    for y in 0..side {
        for x in 0..side {
            let from = ((y + top) * width + x + left) as usize * 4;
            let to = (y * side + x) as usize * 4;
            rounded[to..to + 4].copy_from_slice(&pixels[from..from + 4]);
            let dx = x as f32 + 0.5 - radius;
            let dy = y as f32 + 0.5 - radius;
            let coverage = (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            rounded[to + 3] = (rounded[to + 3] as f32 * coverage).round() as u8;
        }
    }
    Ok((side, side, rounded))
}
fn load_source(url: &str) -> Result<(u32, u32, Vec<u8>), ()> {
    load_source_with_timeout(url, FETCH_TIMEOUT)
}

/// Explicit shortcut preparation reuses the public-CDN and memory limits.
pub(crate) fn shortcut_pixels(url: &str) -> Option<(u32, u32, Vec<u8>)> {
    if url.starts_with("data:image/png;base64,") || url.starts_with("data:image/jpeg;base64,")
        || (url.len() <= 4096 && is_allowed(url)) {
        load_source_with_timeout(url, Duration::from_secs(5)).ok()
    } else { None }
}

fn load_source_with_timeout(url: &str, timeout: Duration) -> Result<(u32, u32, Vec<u8>), ()> {
    if let Some(payload) = url.strip_prefix("data:") {
        return decode_data_url(payload);
    }
    if !is_allowed(url) {
        return Err(());
    }
    let make_agent = || ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .into();
    static POOL:OnceLock<ureq::Agent>=OnceLock::new();
    static THUMBS:OnceLock<ureq::Agent>=OnceLock::new();
    let private;
    let agent=if timeout==FETCH_TIMEOUT {POOL.get_or_init(make_agent)}
        else if timeout==THUMB_FETCH_TIMEOUT {THUMBS.get_or_init(make_agent)}
        else {private=make_agent();&private};
    let mut current = url::Url::parse(url).map_err(|_| ())?;
    let mut response = agent.get(current.as_str()).call().map_err(|_| ())?;
    if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .ok_or(())?;
        current = current.join(location).map_err(|_| ())?;
        if !is_allowed(current.as_str()) {
            return Err(());
        }
        response = agent.get(current.as_str()).call().map_err(|_| ())?;
    }
    if response.status().as_u16() != 200 {
        return Err(());
    }
    let length = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if length.is_some_and(|value| value as usize > MAX_BYTES) {
        return Err(());
    }
    let mut bytes = Vec::new();
    let mut reader = response
        .into_body()
        .into_reader()
        .take(MAX_BYTES as u64 + 1);
    reader.read_to_end(&mut bytes).map_err(|_| ())?;
    if bytes.len() > MAX_BYTES {
        return Err(());
    }
    decode_bytes(&bytes)
}

/// Host only, never the path or query (no image identity or tokens in logs).
fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string))
        .unwrap_or_else(|| "data-url".into())
}

pub(crate) fn is_allowed(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" || parsed.port().is_some() {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    ALLOWED_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

/// `data:image/png;base64,…` (gamerpics, local installation logos).
fn decode_data_url(payload: &str) -> Result<(u32, u32, Vec<u8>), ()> {
    let (meta, body) = payload.split_once(',').ok_or(())?;
    if !meta.contains(";base64") {
        return Err(());
    }
    // Base64 expands by 4/3; reject oversized encodings before allocating.
    if body.len() > MAX_BYTES / 3 * 4 + 4 {
        return Err(());
    }
    let decoded = base64_decode(body).ok_or(())?;
    if decoded.len() > MAX_BYTES {
        return Err(());
    }
    decode_bytes(&decoded)
}

/// Header-first decode: read format and dimensions without allocating pixels,
/// set the decoder's memory limit, then decode. The post-decode size check
/// stays as a second line of defence.
pub(crate) fn decode_bytes(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ()> {
    if bytes.len() > MAX_BYTES {
        return Err(());
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ())?;
    let format = reader.format().ok_or(())?;
    if !matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        return Err(());
    }
    let (width, height) = reader.into_dimensions().map_err(|_| ())?;
    if width == 0 || height == 0 || width > MAX_EDGE || height > MAX_EDGE {
        return Err(());
    }
    let mut limits = image::Limits::default();
    // Compressed JPEG size is not a bound on the decoded pixel buffer.
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    let mut decoder = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    decoder.limits(limits);
    let image = decoder.decode().map_err(|_| ())?;
    if image.width() > MAX_EDGE || image.height() > MAX_EDGE {
        return Err(());
    }
    // Downscale before upload: textures beyond the UI's needs are resampled down
    // once on the worker, which keeps both the result queue and GPU/software
    // memory bounded independently of the source image size.
    let image = if image.width() > TEXTURE_EDGE || image.height() > TEXTURE_EDGE {
        image.resize(
            TEXTURE_EDGE,
            TEXTURE_EDGE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        image
    };
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok((width, height, rgba.into_raw()))
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    const TABLE: [i8; 256] = {
        let mut table = [-1i8; 256];
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut index = 0;
        while index < alphabet.len() {
            table[alphabet[index] as usize] = index as i8;
            index += 1;
        }
        table
    };
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut accumulator: u32 = 0;
    let mut bits = 0;
    for byte in text.bytes() {
        if byte == b'=' {
            break;
        }
        if byte.is_ascii_whitespace() {
            continue;
        }
        let value = TABLE[byte as usize];
        if value < 0 {
            return None;
        }
        accumulator = (accumulator << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_non_allowlisted_and_insecure_urls() {
        assert!(is_allowed(
            "https://store-images.s-microsoft.com/image/apps.1.png"
        ));
        assert!(!is_allowed(
            "http://store-images.s-microsoft.com/image/apps.1.png"
        ));
        assert!(!is_allowed("https://example.com/x.png"));
        assert!(!is_allowed(
            "https://user:pw@store-images.s-microsoft.com/x.png"
        ));
    }

    #[test]
    fn a_failed_full_batch_makes_room_for_another_request() {
        let (requests, queue) = mpsc::channel();
        let (sender, results) = mpsc::channel();
        let mut cache = Artwork {
            entries: HashMap::new(),
            outstanding: 0,
            deferred: false,
            priority: requests.clone(),
            profile: None,
            requests,
            results,
            order: Vec::new(),
            total_pixels: 0,
            slots: HashMap::new(),
            slot_order: VecDeque::new(),
        };
        for idx in 0..MAX_PENDING {
            let url = format!("https://store-images.s-microsoft.com/{idx}");
            cache.request(&url);
            cache.request(&url);
        }
        let last = "https://store-images.s-microsoft.com/next";
        cache.request(last);
        assert_eq!(cache.outstanding, MAX_PENDING);
        assert_eq!(cache.entries.len(), MAX_PENDING);
        let first = queue.recv().unwrap();
        sender.send((first.url.clone(), Err(()))).unwrap();
        assert!(
            cache.poll(),
            "a deferred card needs another paint even after failure"
        );
        cache.request(&first.url);
        assert_eq!(
            cache.outstanding,
            MAX_PENDING - 1,
            "failed images wait for their retry window"
        );
        cache.request(last);
        assert_eq!(cache.outstanding, MAX_PENDING);
        assert!(matches!(cache.entries.get(last), Some(State::Pending)));
    }

    #[test]
    fn visible_hits_keep_their_texture_when_cold_art_is_evicted(){
        let (requests,_queue)=mpsc::channel();let (_sender,results)=mpsc::channel();
        let mut cache=Artwork{entries:HashMap::new(),outstanding:0,deferred:false,priority:requests.clone(),profile:None,requests,results,order:Vec::new(),total_pixels:0,slots:HashMap::new(),slot_order:VecDeque::new()};
        let cost=MAX_TOTAL_PIXELS/2;
        for key in ["visible","hidden"]{cache.entries.insert(key.into(),State::Ready(Image::default()));cache.order.push((key.into(),cost));cache.total_pixels+=cost;}
        assert!(cache.peek("visible").is_some());
        cache.entries.insert("new".into(),State::Ready(Image::default()));cache.order.push(("new".into(),cost));cache.total_pixels+=cost;cache.enforce_lru();
        assert!(cache.peek("visible").is_some());assert!(!cache.entries.contains_key("hidden"));
    }
    #[test]
    fn a_changed_thumb_keeps_only_this_cards_scope_art_while_it_loads() {
        let (requests, queue) = mpsc::channel();
        let (_sender, results) = mpsc::channel();
        let mut cache = Artwork {
            entries: HashMap::new(),
            outstanding: 0,
            deferred: false,
            priority: requests.clone(),
            profile: None,
            requests,
            results,
            order: Vec::new(),
            total_pixels: 0,
            slots: HashMap::new(),
            slot_order: VecDeque::new(),
        };
        let old = "nexus-thumb:https://store-images.s-microsoft.com/image/old";
        let new = "nexus-thumb:https://store-images.s-microsoft.com/image/new";
        cache.insert_fixture(old.into(), Image::default());
        assert!(cache.slot_art("game:alpha", "CZ/one", Some(old), true).is_some());
        // The preferred source changed; the new thumbnail is still loading.
        assert!(cache.slot_art("game:alpha", "CZ/one", Some(new), true).is_some());
        assert!(matches!(cache.entries.get(new), Some(State::Pending)));
        assert_eq!(queue.try_recv().unwrap().url, new, "library thumbs use the shelf request path");
        // Neither another card nor another account/market inherits the artwork.
        assert!(cache.slot_art("game:beta", "CZ/one", Some(new), true).is_none());
        assert!(cache.slot_art("game:alpha", "US/one", Some(new), true).is_none());
        // Rows outside the viewport show decoded textures and never queue work.
        assert!(cache.slot_peek("game:gamma", "CZ/one", Some(new)).is_none());
        assert!(cache.slot_peek("game:alpha", "CZ/one", Some(old)).is_some());
        assert!(queue.try_recv().is_err());
        // Missing metadata keeps this card's own ready artwork.
        assert!(cache.slot_art("game:alpha", "CZ/one", None, true).is_some());
        // A failed replacement keeps the same card's known ready cover.
        cache.entries.insert(new.into(), State::Failed { at: Instant::now() });
        assert!(cache.slot_art("game:alpha", "CZ/one", Some(new), true).is_some());
        assert!(cache.slot_art("game:alpha", "US/one", Some(new), true).is_none());
        // A ready replacement takes over the slot.
        cache.insert_fixture(new.into(), Image::default());
        assert!(cache.slot_art("game:alpha", "CZ/one", Some(new), true).is_some());
        assert_eq!(cache.slots.get("game:alpha").unwrap().url, new);
        assert_eq!(cache.slots.get("game:alpha").unwrap().scope, "CZ/one");
    }

    #[test]
    fn slot_memory_evicts_one_entry_at_the_cap() {
        let (requests, _queue) = mpsc::channel();
        let (_sender, results) = mpsc::channel();
        let mut cache = Artwork {
            entries: HashMap::new(),
            outstanding: 0,
            deferred: false,
            priority: requests.clone(),
            profile: None,
            requests,
            results,
            order: Vec::new(),
            total_pixels: 0,
            slots: HashMap::new(),
            slot_order: VecDeque::new(),
        };
        let url = "nexus-thumb:https://store-images.s-microsoft.com/image/cap";
        cache.insert_fixture(url.into(), Image::default());
        for index in 0..MAX_SLOTS + 2 {
            assert!(cache.slot_art(&format!("game:{index}"), "CZ", Some(url), false).is_some());
        }
        assert_eq!(cache.slots.len(), MAX_SLOTS);
        assert_eq!(cache.slot_order.len(), MAX_SLOTS);
        assert!(!cache.slots.contains_key("game:0"));
        assert!(cache.slots.contains_key(&format!("game:{}", MAX_SLOTS + 1)));
        assert_eq!(cache.slot_order.front().map(String::as_str), Some("game:2"));
        assert_eq!(cache.total_pixels, 0, "slot memory must not pin textures");
    }

    #[test]
    fn decodes_large_compressed_hero_and_downscales_it() {
        use image::ImageEncoder;
        let mut encoded = Vec::new();
        let (width, height) = (3840, 2160);
        let rgb = vec![100u8; (width * height * 3) as usize];
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 80)
            .write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert!(encoded.len() < MAX_BYTES && rgb.len() > MAX_BYTES);
        let (w, h, pixels) = decode_bytes(&encoded).unwrap();
        assert_eq!((w, h), (1024, 576));
        assert_eq!(pixels.len(), (w * h * 4) as usize);
    }

    #[test]
    fn base64_cap_is_checked_before_decode() {
        let huge = format!("data:image/png;base64,{}", "A".repeat(MAX_BYTES));
        assert!(decode_data_url(huge.trim_start_matches("data:")).is_err());
    }
}
