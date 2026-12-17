//! Host-backed image request state for HTMLImageElement.
//!
//! Resource bytes and decoding remain the embedder's responsibility through
//! `ImageResolver`; a resolver may return encoded bytes (`ImageState::Lazy`), in which
//! case a request keeps only the header size and the pixels are decoded on demand into a
//! bounded cache. This module tracks current and pending image requests,
//! publishes the current bitmap to the render session, and leaves
//! event dispatch to the realm's user-agent task queue.

use lumen_html::{
    Document, Namespace, NodeId, NodeKind,
    layout::{ImageResolver, ImageState, NodeBitmap},
    observe::{ObservedKind, ObservedMutation},
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ImageEventKind {
    Load,
    Error,
}

impl ImageEventKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Error => "error",
        }
    }
}

#[derive(Clone,Copy,Debug)]
pub(crate) struct QueuedImageEvent {
    pub(crate) node: NodeId,
    pub(crate) generation: u64,
    /// Image Button fetch completions survive later source/type changes.
    pub(crate) captured_input: bool,
    pub(crate) input_task: Option<core::num::NonZeroUsize>,
    pub(crate) kind: ImageEventKind,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ImageSnapshot {
    pub(crate) complete: bool,
    pub(crate) current_src: String,
    pub(crate) natural_width: u32,
    pub(crate) natural_height: u32,
    /// Exact committed dimensions precede the unsigned WebIDL projection.
    #[cfg(any(test, feature = "image"))]
    pub(crate) natural_size: Option<(f64,f64)>,
}

/// The image source state exposed to canvas consumers. Pending or absent
/// requests are unusable without being broken; a decoded current image stays
/// usable while a replacement request is pending.
#[cfg(any(test, feature = "image"))]
pub(crate) enum CanvasImageState {
    Available(NodeBitmap),
    Unavailable,
    Broken,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RequestState {
    #[default]
    Unavailable,
    Loading,
    Available,
    Broken,
}

/// What a settled image keeps: only this stays per image once nothing is in flight.
struct ImageRequest {
    current_src: Arc<str>,
    generation: u64,
    image: Option<NodeBitmap>,
    // Only SVG-like decoded resources carry resolver-defined natural sizes.
    intrinsic:Option<Box<lumen_html::object::IntrinsicSize>>,
    density:f64,
    state: RequestState,
    event_queued: bool,
    origin_clean: bool,
}

/// Fetch parameters of the request being loaded; dropped when it completes.
struct LoadParams {
    force_error: bool,
    response_policy:Option<ResponsePolicy>,
    parameters:lumen_html::layout::ImageRequestParameters,
}

/// In-flight state, allocated when a source update starts a load and dropped when it settles.
/// `load` belongs to `pending` when present, otherwise to the loading current request.
struct Flight {
    pending: Option<ImageRequest>,
    load: LoadParams,
}

thread_local! {
    static EMPTY_SOURCE:Arc<str>=Arc::from("");
    static EMPTY_BASE:Rc<str>=Rc::from("");
}

impl Default for ImageRequest {
    fn default()->Self {Self{current_src:EMPTY_SOURCE.with(Arc::clone),generation:0,state:RequestState::Unavailable,image:None,intrinsic:None,density:1.0,event_queued:false,origin_clean:false}}
}
impl ImageRequest {
    fn loading(current_src: Arc<str>, generation: u64) -> Self {
        Self {current_src,generation,state:RequestState::Loading,..Self::default()}
    }
    fn intrinsic(&self)->Option<lumen_html::object::IntrinsicSize> {self.intrinsic.as_deref().copied()}
}
impl LoadParams {
    fn new(force_error:bool,parameters:lumen_html::layout::ImageRequestParameters,response_policy:Option<ResponsePolicy>)->Self {
        Self{force_error,response_policy,parameters}
    }
}

struct Request {
    // The outer option records whether DOM attributes have been observed yet;
    // its inner option distinguishes an omitted src from src="".
    selected_source: Option<Option<Arc<str>>>,
    selected_crossorigin: Option<Option<bool>>,
    selected_density:Option<f64>,
    observed_version:Option<u64>,
    environment_dirty:bool,
    auto_width:Option<f32>,
    selection_dirty: bool,
    selection_generation: u64,
    base: Rc<str>,
    current: ImageRequest,
    flight: Option<Box<Flight>>,
    // None is the img algorithm; input availability and representation differ.
    input_represents_current: Option<bool>,
    // Current-node retention proof, independent of original-client load blocking.
    input_loading: usize,
    // A completed request can satisfy a later source update from the
    // document's available-image list. That update still queues its own load
    // event, but does not need to resolve or decode the URL again.
    ready_event: Option<ImageEventKind>,
    // Fingerprint of the last published image and metadata; 0 means nothing was published.
    published_key: u64,
}

impl Default for Request {
    fn default()->Self {
        Self{selected_source:None,selected_crossorigin:None,selected_density:None,observed_version:None,environment_dirty:false,
            auto_width:None,selection_dirty:false,selection_generation:0,base:EMPTY_BASE.with(Rc::clone),current:ImageRequest::default(),
            flight:None,input_represents_current:None,input_loading:0,ready_event:None,published_key:0}
    }
}

#[derive(Default)]
pub(crate) struct ImageLoader {
    resolver: RefCell<Option<Rc<dyn ImageResolver>>>,
    policy: RefCell<Option<Rc<dyn Fn(&str)->Result<lumen_common::csp::Decision,lumen_common::csp::Error>>>>,
    response_policy:RefCell<Option<Rc<dyn Fn()->ResponsePolicy>>>,
    policy_violations: RefCell<Vec<lumen_common::csp::Violation>>,
    policy_overflow: Cell<bool>,
    selection_environment:Cell<Option<(lumen_html::css::MediaEnvironment,f64)>>,
    auto_inputs_epoch:Cell<Option<(u64,u64,usize,u64)>>,
    requests: RefCell<HashMap<NodeId, Box<Request>>>,
    /// Superset of the nodes whose request is loading or owes a ready event; completion passes
    /// walk only these, and drop the ones that settled.
    active: RefCell<HashSet<NodeId>>,
    bitmap_updates: RefCell<HashMap<NodeId, (Option<NodeBitmap>,lumen_html::responsive_images::ImageMetadata)>>,
    /// Images which may take their width from the rendered box (`sizes=auto`): the only requests
    /// whose auto width is re-measured when the frame changes.
    auto_nodes: RefCell<HashSet<NodeId>>,
    shared_base: RefCell<Rc<str>>,
    next_generation: Cell<u64>,
    tree_generation: Cell<u64>,
    /// Bumped by changes that can alter which images the document owns or how they are
    /// selected; a plain `src` write on one image does not touch the others.
    structure_generation: Cell<u64>,
    discovery: RefCell<Discovery>,
    needs_scan: Cell<bool>,
    has_dirty: Cell<bool>,
    dirty_all: Cell<bool>,
    dirty_nodes: RefCell<Vec<NodeId>>,
    loading_remaining: Cell<bool>,
    polled_generation: Cell<Option<u64>>,
    pending_scratch: RefCell<Vec<NodeId>>,
    input_fetches: RefCell<Option<InputFetches>>,
    input_budget_failed: Cell<bool>,
    /// `HTMLImageElement.decode()` promises waiting for the element's request to settle.
    decode_waiters: RefCell<Vec<(NodeId, lumen_js::embed::Deferred)>>,
    /// Decoded `blob:` image resources for the current completion pass. Object URLs live in
    /// interpreter state the embedder's resolver cannot reach, so the realm decodes them first.
    blob_images: RefCell<HashMap<String, ImageState>>,
}

/// Image discovery results reused while the tree, image attributes and base
/// URL are unchanged, together with scratch buffers for the completion pump.
#[derive(Default)]
struct Discovery {
    key: Option<(u64, usize)>,
    structure: Option<u64>,
    base: String,
    nodes: Vec<NodeId>,
    seen: HashSet<NodeId>,
    stale: Vec<NodeId>,
    pending: Vec<PendingLoad>,
}

struct PendingLoad {
    node: NodeId,
    generation: u64,
    current_src: Arc<str>,
    base: Rc<str>,
    force_error: bool,
    response_policy:Option<ResponsePolicy>,
    parameters:lumen_html::layout::ImageRequestParameters,
}
// These are live fetches, rather than another image cache. Source and base
// buffers are leased until the response completes; recycled slots keep the
// outstanding-request arena bounded by the existing HTML resource authority.
struct InputFetch {
    node: NodeId,
    request: ImageRequest,
    load: LoadParams,
    base: lumen_common::limits::BudgetedString,
    _source: lumen_common::limits::ByteLease,
}
pub(crate) struct InputCompletion {request:ImageRequest,_source:lumen_common::limits::ByteLease}
struct InputFetchSlot {fetch:Option<InputFetch>,completed_node:Option<NodeId>,next_free:Option<usize>}
struct InputFetches {
    budget: Arc<lumen_common::limits::ByteBudget>,
    records: lumen_common::limits::BudgetedVec<InputFetchSlot>,
    free:Option<usize>,
    outstanding:usize,
}
impl InputFetches {
    fn new() -> Self {
        let budget=lumen_common::limits::ByteBudget::new(lumen_html::html::MAX_HTML_BYTES);
        let records=lumen_common::limits::BudgetedVec::new(budget.clone(),
            (lumen_html::html::MAX_HTML_BYTES / std::mem::size_of::<InputFetchSlot>())
                .min(super::scheduling::MAX_PENDING_HTML_TASKS));
        Self {budget,records,free:None,outstanding:0}
    }
    fn push(&mut self,node:NodeId,request:ImageRequest,load:LoadParams,base:&str)->Result<(),lumen_common::limits::size::TooLarge> {
        use lumen_common::limits::size::TooLarge;
        let source=self.budget.reserve(request.current_src.len()).ok_or(TooLarge)?;
        let base=lumen_common::limits::BudgetedString::copy(base,&self.budget)?;
        let fetch=InputFetch {node,request,load,base,_source:source};
        let result=if let Some(index)=self.free {
            let slot=&mut self.records.as_mut_slice()[index];
            self.free=slot.next_free.take();slot.fetch=Some(fetch);Ok(())
        } else {self.records.push(InputFetchSlot{fetch:Some(fetch),completed_node:None,next_free:None})};
        if result.is_ok(){self.outstanding+=1;}result
    }
}
impl Request {
    fn is_loading(&self)->bool {
        self.current.state==RequestState::Loading || self.pending().is_some()
    }
    fn pending(&self)->Option<&ImageRequest> {
        self.flight.as_deref().and_then(|flight|flight.pending.as_ref())
    }
}
type ResponsePolicy=Rc<dyn Fn(&str,&str,u32)->Result<lumen_common::csp::Decision,lumen_common::csp::Error>>;

impl ImageLoader {
    /// Requests of one document share the base URL allocation instead of each owning a copy.
    fn intern_base(&self, base: &str) -> Rc<str> {
        let mut shared = self.shared_base.borrow_mut();
        if &**shared != base {
            *shared = Rc::from(base);
        }
        shared.clone()
    }


    pub(crate) fn invalidate_environment(&self) {
        for request in self.requests.borrow_mut().values_mut(){request.environment_dirty=true;}
        self.mark_dirty(None);self.mark_scan_needed();
    }
    /// Rendering supplies all selection inputs. Warm requests reuse their
    /// parsed/request state until actual environment or auto-size inputs change.
    pub(crate) fn configure_selection(&self,session:&mut lumen_html::session::RenderSession,dpr:f64,base:&str) {
        self.refresh_discovery(session.document(),base);
        let environment=session.media_environment();
        if self.selection_environment.replace(Some((environment,dpr)))!=Some((environment,dpr)){self.invalidate_environment();}
        let epoch=(session.document().version(),session.frame_id(),self.requests.borrow().len(),self.tree_generation.get());
        if self.auto_inputs_epoch.get()==Some(epoch){return;}
        let mut dropped=Vec::new();
        for &node in self.auto_nodes.borrow().iter() {
            let mut requests=self.requests.borrow_mut();let Some(request)=requests.get_mut(&node)else{dropped.push(node);continue};
            let connected=session.document().is_connected_element(node);
            let width=if connected{session.image_auto_sizes_width(node)}else{None};
            let next=if connected{width.or(request.auto_width)}else{None};
            if next!=request.auto_width {request.auto_width=next;request.environment_dirty=true;self.mark_dirty(Some(node));self.mark_scan_needed();}
            if next.is_none()&&!lumen_html::responsive_images::allows_auto_sizes(session.document(),node){dropped.push(node);}
        }
        if !dropped.is_empty(){let mut auto_nodes=self.auto_nodes.borrow_mut();for node in dropped{auto_nodes.remove(&node);}lumen_common::fasthash::shrink_sparse_set(&mut auto_nodes);}
        self.auto_inputs_epoch.set(Some((session.document().version(),session.frame_id(),self.requests.borrow().len(),self.tree_generation.get())));
    }
    /// Drops the state of nodes the document has freed. Discovery only prunes when the tree
    /// structure changes, so a page that keeps creating `Image`s without touching the tree would
    /// otherwise keep one request per freed element.
    pub(crate) fn reclaim_nodes(&self,document:&Document) {
        let Ok(mut requests)=self.requests.try_borrow_mut()else{return};
        let before=requests.len();
        requests.retain(|&node,_|document.kind(node).is_ok());
        if requests.len()==before{return}
        lumen_common::fasthash::shrink_sparse(&mut requests);
        drop(requests);
        self.active.borrow_mut().retain(|&node|document.kind(node).is_ok());
        self.auto_nodes.borrow_mut().retain(|&node|document.kind(node).is_ok());
        self.bitmap_updates.borrow_mut().retain(|&node,_|document.kind(node).is_ok());
        self.dirty_nodes.borrow_mut().retain(|&node|document.kind(node).is_ok());
    }
    pub(crate) fn set_policy(&self,policy:Rc<dyn Fn(&str)->Result<lumen_common::csp::Decision,lumen_common::csp::Error>>) {
        *self.policy.borrow_mut()=Some(policy);
    }
    pub(crate) fn set_response_policy(&self,policy:Rc<dyn Fn()->ResponsePolicy>){*self.response_policy.borrow_mut()=Some(policy);}
    pub(crate) fn take_policy_violations(&self)->Result<Vec<lumen_common::csp::Violation>,lumen_common::csp::Error> {
        if self.policy_overflow.replace(false) {self.policy_violations.borrow_mut().clear();return Err(lumen_common::csp::Error::Capacity)}
        Ok(std::mem::take(&mut *self.policy_violations.borrow_mut()))
    }
    fn policy_blocks(&self,source:&str)->bool {
        let policy=self.policy.borrow().clone();let Some(policy)=policy else{return false};
        self.record_policy_decision(policy(source))
    }
    fn record_policy_decision(&self,result:Result<lumen_common::csp::Decision,lumen_common::csp::Error>)->bool {
        let decision=match result {Ok(decision)=>decision,Err(lumen_common::csp::Error::Capacity)=>{self.policy_overflow.set(true);return true},Err(lumen_common::csp::Error::InvalidUrl)=>return true};
        let mut pending=self.policy_violations.borrow_mut();
        // Bound pending reporting metadata while getter-driven source selection
        // runs without an engine task context. Exhaustion fails closed.
        if pending.len().saturating_add(decision.violations.len())>256 {self.policy_overflow.set(true);return true}
        pending.extend(decision.violations);decision.blocked
    }
    pub(crate) fn set_resolver(&self, resolver: Rc<dyn ImageResolver>) {
        let mut installed = self.resolver.borrow_mut();
        if installed
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, &resolver))
        {
            return;
        }
        *installed = Some(resolver);
        drop(installed);
        self.mark_scan_needed();

        for request in self.requests.borrow_mut().values_mut() {
            if request.current.state == RequestState::Loading {
                request.current.generation = self.allocate_generation();
            }
            if let Some(pending) = request.flight.as_mut().and_then(|flight|flight.pending.as_mut()) {
                pending.generation = self.allocate_generation();
            }
        }
    }

    pub(crate) fn on_mutation(&self, document: &Document, mutation: &ObservedMutation) {
        match &mutation.kind {
            ObservedKind::TextSplit { .. } | ObservedKind::TextMerge { .. } | ObservedKind::SlotAssignment | ObservedKind::ChildListReplacement { .. } => {}
            ObservedKind::ChildList { .. } | ObservedKind::ChildListMany { .. } => {
                self.bump_tree_generation();self.mark_scan_needed();
                self.note_picture_change(document,mutation.target);
                for node in mutation.kind.added_nodes().chain(mutation.kind.removed_nodes()) {
                    if is_html_image(document,node) && (lumen_html::forms::html_element_local_name(document,node)!=Some("input")
                        || !self.requests.borrow().contains_key(&node)) {self.note_source_change(document,node);}
                }
                // Newly parsed nested inputs own their initial source before
                // a following author script can replace it in the same turn.
                for node in input_mutation_nodes(document,mutation) {
                    if !self.requests.borrow().contains_key(&node) {self.note_source_change(document,node);}
                }
            }
            ObservedKind::Attribute {name,old_value,namespace_uri} if namespace_uri.is_none()
                &&name.eq_ignore_ascii_case("type")&&lumen_html::forms::html_element_local_name(document,mutation.target)==Some("input")=>{
                if lumen_html::forms::input_type_state(document,mutation.target)=="image" {
                    self.note_input_image_entry(document,mutation.target);
                }else if old_value.as_deref().is_some_and(|value|value.eq_ignore_ascii_case("image")) {
                    self.bump_tree_generation();self.mark_scan_needed();
                }
            }
            ObservedKind::Attribute {
                name,
                old_value,
                namespace_uri,
            } if is_html_image(document, mutation.target) => {
                if namespace_uri.is_some() {
                    return;
                }
                if name.eq_ignore_ascii_case("src") {
                    self.note_source_change(document, mutation.target);
                } else if lumen_html::forms::html_element_local_name(document,mutation.target)==Some("img") && ["srcset", "sizes", "referrerpolicy", "decoding", "loading"]
                    .iter()
                    .any(|relevant| name.eq_ignore_ascii_case(relevant))
                {
                    self.note_source_change(document,mutation.target);
                } else if lumen_html::forms::html_element_local_name(document,mutation.target)==Some("img") && name.eq_ignore_ascii_case("crossorigin")
                    && crossorigin_state(old_value.as_deref())
                        != image_crossorigin(document, mutation.target)
                {
                    // crossorigin is relevant when its parsed state changes,
                    // not merely when its raw spelling is different.
                    self.note_source_change(document, mutation.target);
                }
            }
            ObservedKind::Attribute{name,namespace_uri,..} if namespace_uri.is_none()
                &&matches!(document.kind(mutation.target),Ok(NodeKind::Element{namespace:Namespace::Html,name:tag,..})if tag=="source")
                &&["srcset","sizes","media","type","width","height"].iter().any(|attribute|name.eq_ignore_ascii_case(attribute))=>{
                if let Some(parent)=document.parent(mutation.target).ok().flatten(){self.note_picture_change(document,parent);}
            }
            _ => {}
        }
    }
    fn track_auto(&self,document:&Document,node:NodeId) {
        if lumen_html::responsive_images::allows_auto_sizes(document,node){self.auto_nodes.borrow_mut().insert(node);}
    }
    fn note_picture_change(&self,document:&Document,parent:NodeId) {
        if !matches!(document.kind(parent),Ok(NodeKind::Element{namespace:Namespace::Html,name,..})if name=="picture"){return;}
        let mut current=document.first_child(parent).ok().flatten();let mut remaining=document.node_count();
        while let Some(node)=current {if remaining==0{break;}remaining-=1;current=document.next_sibling(node).ok().flatten();if is_html_image(document,node){self.note_source_change(document,node);}}
    }

    fn note_input_image_entry(&self,document:&Document,node:NodeId) {
        let source=document.get_attribute_ns_ref(node,None,"src").ok().flatten();
        let mut requests=self.requests.borrow_mut();
        // Returning to Image Button with the unchanged source preserves its
        // available image or in-flight fetch; it does not queue a second load.
        let Some(request)=requests.get_mut(&node) else {
            drop(requests);
            if source.is_some(){self.note_source_change(document,node);}
            return;
        };
        let unchanged=request.selected_source.as_ref().is_some_and(|selected|selected.as_deref()==source);
        request.observed_version=None;
        if !unchanged {request.selection_dirty=true;}
        self.mark_dirty(Some(node));self.bump_tree_generation();self.mark_scan_needed();
    }

    fn note_source_change(&self, document: &Document, node: NodeId) {
        if !is_html_image(document, node) {
            return;
        }
        let mut requests = self.requests.borrow_mut();
        // The first src mutation often happens on a detached `new Image()`.
        // Register it here so the host pump can retain and resolve it even
        // though it is not reachable from the document tree.
        let request = requests.entry(node).or_default();
        self.track_auto(document,node);
        // Capture the effective base when the source update is processed,
        // rather than reusing the previous request's base. Even assigning the
        // same relative src can select a new URL after a base change.
        request.selection_dirty = true;
        self.mark_dirty(Some(node));
        self.tree_generation.set(self.tree_generation.get().wrapping_add(1));
        self.mark_scan_needed();
        // Invalidate any completion task already queued for the previous
        // selection immediately. The next synchronization either preserves
        // its in-flight request or stages a fresh cached completion.
        if lumen_html::forms::html_element_local_name(document,node)!=Some("input") {
            request.selection_generation = self.allocate_generation();
        }
    }

    /// Qualifying Image Button mutations start individual fetches synchronously.
    /// The ordinary img update algorithm remains coalesced by its existing pump.
    pub(crate) fn input_mutation_needs_selection(&self,document:&Document,mutation:&ObservedMutation)->bool {
        input_mutation_nodes(document,mutation).any(|node|self.has_dirty_source(node))
    }
    pub(crate) fn synchronize_input_mutation(&self,document:&Document,mutation:&ObservedMutation,base:&str,
        mut retain:impl FnMut(NodeId)) {
        for node in input_mutation_nodes(document,mutation) {
            if self.has_dirty_source(node) {
                self.synchronize_node(document,node,base);retain(node);
            }
        }
    }
    pub(crate) fn take_input_budget_failure(&self)->bool {self.input_budget_failed.replace(false)}

    pub(crate) fn has_dirty_source(&self, node: NodeId) -> bool {
        self.requests
            .borrow()
            .get(&node)
            .is_some_and(|request| request.selection_dirty||request.environment_dirty)
    }

    fn mark_dirty(&self, node: Option<NodeId>) {
        self.has_dirty.set(true);
        match node {
            Some(node) if !self.dirty_all.get() => self.dirty_nodes.borrow_mut().push(node),
            Some(_) => {}
            None => self.dirty_all.set(true),
        }
    }

    pub(crate) fn has_dirty_requests(&self) -> bool {
        self.has_dirty.get()
    }

    /// Selects sources for requests whose src or crossorigin changed, so the
    /// current bitmap is replaced or cleared before it is next published.
    pub(crate) fn synchronize_dirty(&self, document: &Document, base: &str) {
        if !self.has_dirty.replace(false) {
            return;
        }
        let all = self.dirty_all.replace(false);
        let listed = std::mem::take(&mut *self.dirty_nodes.borrow_mut());
        let dirty = if all {
            self.requests
                .borrow()
                .iter()
                .filter_map(|(&node, request)| (request.selection_dirty||request.environment_dirty||request.observed_version.is_none()).then_some(node))
                .collect::<Vec<_>>()
        } else {
            let requests = self.requests.borrow();
            listed.into_iter()
                .filter(|node| requests.get(node).is_some_and(|request| request.selection_dirty||request.environment_dirty||request.observed_version.is_none()))
                .collect::<Vec<_>>()
        };
        for node in dirty {
            self.synchronize_node(document, node, base);
        }
    }

    fn synchronize_node(&self, document: &Document, node: NodeId, base: &str) -> bool {
        if !is_html_image(document,node){return false;}
        if self.requests.borrow().get(&node).is_some_and(|request|!request.selection_dirty&&!request.environment_dirty&&request.observed_version==Some(document.version())&&&*request.base==base&&request.selected_source.is_some()){return true;}
        let (auto_width,deferred)=self.requests.borrow().get(&node).map_or((None,false),|request|(request.auto_width,request.environment_dirty&&!request.selection_dirty&&request.pending().is_some()));
        // HTML's environment algorithm leaves an in-flight pending selection
        // alone. Relevant source mutations can still replace that request.
        if deferred{return true;}
        let input_image=lumen_html::forms::html_element_local_name(document,node)==Some("input");
        let selection=if !input_image&&self.selection_environment.get().is_some(){
            let (environment,dpr)=self.selection_environment.get().expect("selection environment checked");
            match lumen_html::responsive_images::select_for_device(document,node,environment,dpr,auto_width) {
                Ok(Some(selection))=>selection,
                Ok(None)=>return false,
                Err(_)=>lumen_html::responsive_images::Selection{source:Some(String::new()),density:1.0,dimension_source:node},
            }
        }else{
            let Some(source)=image_source(document,node)else{return false};
            lumen_html::responsive_images::Selection{source,density:1.0,dimension_source:node}
        };
        let crossorigin=image_crossorigin(document,node);
        let mut requests=self.requests.borrow_mut();let request=requests.entry(node).or_default();
        request.observed_version=Some(document.version());
        if !request.selection_dirty&&request.selected_source.as_ref().is_some_and(|selected|selected.as_deref()==selection.source.as_deref())
            &&request.selected_density==Some(selection.density)&&request.selected_crossorigin==Some(crossorigin) {
            request.environment_dirty=false;return true;
        }
        request.environment_dirty=false;
        self.select_source(request,node,selection.source,selection.density,crossorigin,base,input_image);
        true
    }

    fn select_source(
        &self,
        request: &mut Request,
        node: NodeId,
        source: Option<String>,
        density:f64,
        crossorigin: Option<bool>,
        base: &str,
        input_image:bool,
    ) {
        request.selection_dirty = false;
        request.selected_density=Some(density);
        self.mark_scan_needed();
        let cors_mode_changed = request.selected_crossorigin != Some(crossorigin);
        let Some(source) = source else {
            if input_image {
                request.selection_generation=self.allocate_generation();
                request.selected_source=Some(None);request.selected_crossorigin=Some(None);
                request.input_represents_current=Some(false);
                request.base=self.intern_base(base);self.stage_current_image(request,node);return;
            }
            request.selection_generation = self.allocate_generation();
            request.ready_event = None;
            request.selected_source = Some(None);
            request.selected_crossorigin = Some(crossorigin);
            request.base = self.intern_base(base);
            request.current = ImageRequest::default();
            request.flight = None;
            self.stage_current_image(request, node);
            return;
        };

        let current_src: Arc<str> = if source.is_empty() {
            EMPTY_SOURCE.with(Arc::clone)
        } else {
            Arc::from(resolved_url(&source, base))
        };
        let source: Arc<str> = if *current_src == *source {current_src.clone()} else {Arc::from(source)};
        let force_error = source.is_empty() || current_src.is_empty();
        if input_image&&force_error {
            // Image Button aborts missing/empty/unparseable sources without
            // an error event or discarding an already available image.
            request.selection_generation=self.allocate_generation();
            request.selected_source=Some(Some(source));request.selected_crossorigin=Some(None);
            request.input_represents_current=Some(false);
            request.base=self.intern_base(base);self.stage_current_image(request,node);return;
        }

        if input_image {
            // Unlike img's update-image-data algorithm, every qualifying input
            // source update fetches and owns a response-end completion task.
            let generation=self.allocate_generation();
            request.selection_generation=generation;
            request.ready_event=None;
            request.selected_source=Some(Some(source));
            request.selected_crossorigin=Some(None);
            request.base=self.intern_base(base);
            request.input_represents_current=Some(request.current.state==RequestState::Available
                && request.current.current_src==current_src);
            self.stage_current_image(request,node);
            let next=ImageRequest::loading(current_src,generation);
            let load=LoadParams::new(self.policy_blocks(&next.current_src),lumen_html::layout::ImageRequestParameters::image_button(),
                self.response_policy.borrow().as_ref().map(|capture|capture()));
            let mut fetches=self.input_fetches.borrow_mut();
            if fetches.get_or_insert_with(InputFetches::new).push(node,next,load,base).is_err() {
                // Selection has already consumed this mutation. Exhaustion is
                // surfaced by the host pump, never retried as a stale source.
                self.input_budget_failed.set(true);return;
            }
            request.input_loading+=1;
            return;
        }

        if let Some(flight) = request.flight.as_ref() {
            if !cors_mode_changed
                && flight.pending.as_ref().is_some_and(|pending|pending.current_src == current_src)
                && flight.load.force_error == force_error
            {
                // Updating image data step 14 returns for an unchanged pending
                // URL. Its pixel density remains captured by that request; the
                // later source mutation must not prepare it again.
                // The in-flight request already represents this selection.
                // Keep it alive, while invalidating any event queued for the
                // previous current request.
                request.selection_generation = self.allocate_generation();
                request.ready_event = None;
                request.selected_source = Some(Some(source));
                request.selected_crossorigin = Some(crossorigin);
                request.base = self.intern_base(base);
                return;
            }
        }

        // Actual request preparation checks CSP before either provider I/O or
        // reuse of an available bitmap; an unchanged pending fetch keeps its
        // already captured policy decision. Selection generation invalidates
        // stale load/error events through the existing image state machine.
        let force_error = force_error || (!current_src.is_empty() && self.policy_blocks(&current_src));

        if !cors_mode_changed
            && !force_error
            && request.current.state == RequestState::Available
            && request.current.current_src == current_src
        {
            // This is the available-image fast path: reuse the decoded bitmap,
            // but give this source update a fresh event generation. Any event
            // queued for an earlier selection becomes stale, and the new load
            // event is queued by the next host pump without resolving again.
            request.selection_generation = self.allocate_generation();
            request.ready_event = Some(ImageEventKind::Load);
            request.current.event_queued = true;
            self.active.borrow_mut().insert(node);
            request.current.density=density;
            request.selected_source = Some(Some(source));
            request.selected_crossorigin = Some(crossorigin);
            request.base = self.intern_base(base);
            request.flight = None;
            self.stage_current_image(request, node);
            return;
        }

        request.selection_generation = self.allocate_generation();
        request.ready_event = None;
        self.mark_scan_needed();
        request.selected_source = Some(Some(source));
        request.selected_crossorigin = Some(crossorigin);
        request.base = self.intern_base(base);
        self.active.borrow_mut().insert(node);
        let mut next = ImageRequest::loading(current_src, self.allocate_generation());
        next.density=density;
        let load=LoadParams::new(force_error,
            if input_image {lumen_html::layout::ImageRequestParameters::image_button()}else{lumen_html::layout::ImageRequestParameters::html_image(crossorigin)},
            self.response_policy.borrow().as_ref().map(|capture|capture()));
        if request.current.state == RequestState::Available {
            request.flight = Some(Box::new(Flight{pending:Some(next),load}));
        } else {
            request.current = next;
            request.flight = Some(Box::new(Flight{pending:None,load}));
        }
        self.stage_current_image(request, node);
    }

    fn stage_current_image(&self,request:&mut Request,node:NodeId) {
        let hidden=request.input_represents_current==Some(false);
        let key=publication_key(&request.current,hidden);
        if request.published_key==key{return;}
        request.published_key=key;
        let metadata=lumen_html::responsive_images::ImageMetadata{intrinsic:request.current.intrinsic(),density:request.current.density,
            source:(!request.current.current_src.is_empty()).then(||request.current.current_src.clone())};
        let image=if hidden{None}else{request.current.image.clone()};
        self.bitmap_updates.borrow_mut().insert(node,(image,metadata));
    }
    pub(crate) fn take_bitmap_updates(&self)->Vec<(NodeId,Option<NodeBitmap>,lumen_html::responsive_images::ImageMetadata)> {
        self.bitmap_updates.borrow_mut().drain().map(|(node,(image,metadata))|(node,image,metadata)).collect()
    }

    pub(crate) fn snapshot(&self, document: &Document, node: NodeId, base: &str,scheme:lumen_html::css::UsedColorScheme) -> ImageSnapshot {
        if !self.synchronize_node(document, node, base) {
            return ImageSnapshot {
                complete: true,
                ..ImageSnapshot::default()
            };
        }
        let requests = self.requests.borrow();
        let Some(request) = requests.get(&node) else {
            return ImageSnapshot {
                complete: true,
                ..ImageSnapshot::default()
            };
        };
        let complete = match request.selected_source.as_ref() {
            Some(None) => true,
            Some(Some(source)) if source.is_empty() => true,
            Some(Some(_)) => {
                request.pending().is_none()
                    && matches!(
                        request.current.state,
                        RequestState::Available | RequestState::Broken
                    )
            }
            None => true,
        };
        let dimensions=self.request_natural_dimensions(node,request,scheme);
        ImageSnapshot {
            complete,
            current_src: request.current.current_src.to_string(),
            natural_width: dimensions.map_or(0, |size| natural_dimension(size.0)),
            natural_height: dimensions.map_or(0, |size| natural_dimension(size.1)),
            #[cfg(any(test, feature = "image"))]
            natural_size: dimensions,
        }
    }

    fn request_natural_dimensions(&self,node:NodeId,request:&Request,scheme:lumen_html::css::UsedColorScheme)->Option<(f64,f64)> {
        let image=request.current.image.as_ref()?;
        let owner=match image {
            NodeBitmap::Decoded(image)=>self.resolver.borrow().as_ref().and_then(|resolver|resolver.node_image_intrinsic_size(node,image,scheme)),
            NodeBitmap::Lazy(_)=>None,
        };
        let intrinsic=owner.or(request.current.intrinsic()).unwrap_or(lumen_html::object::IntrinsicSize{width:Some(image.width() as f32),height:Some(image.height() as f32),ratio:None});
        Some(intrinsic.dimensions_at_density((300.0,150.0),request.current.density))
    }
    /// Width/height fallback does not materialize currentSrc or a full snapshot.
    pub(crate) fn natural_dimensions(&self,document:&Document,node:NodeId,base:&str,scheme:lumen_html::css::UsedColorScheme)->Option<(f64,f64)> {
        if !self.synchronize_node(document,node,base){return None;}
        self.request_natural_dimensions(node,self.requests.borrow().get(&node)?,scheme)
    }

    pub(crate) fn add_decode_waiter(&self, node: NodeId, deferred: lumen_js::embed::Deferred) {
        self.decode_waiters.borrow_mut().push((node, deferred));
    }

    pub(crate) fn take_decode_waiters(&self) -> Vec<(NodeId, lumen_js::embed::Deferred)> {
        std::mem::take(&mut *self.decode_waiters.borrow_mut())
    }

    /// `Some(true)` once the element's request is completely available, `Some(false)` when it is
    /// broken or there is no source to decode, `None` while a request is still in flight.
    pub(crate) fn decode_outcome(&self, document: &Document, node: NodeId, base: &str) -> Option<bool> {
        if !self.synchronize_node(document, node, base) {
            return Some(false);
        }
        let requests = self.requests.borrow();
        let Some(request) = requests.get(&node) else {
            return Some(false);
        };
        match request.selected_source.as_ref() {
            None | Some(None) => Some(false),
            Some(Some(source)) if source.is_empty() => Some(false),
            Some(Some(_)) if request.pending().is_some() => None,
            Some(Some(_)) => match request.current.state {
                RequestState::Available => Some(match request.current.image.as_ref() {
                    Some(NodeBitmap::Lazy(lazy))=>lazy.pixels().is_some(),
                    _=>true,
                }),
                RequestState::Broken => Some(false),
                RequestState::Unavailable | RequestState::Loading => None,
            },
        }
    }

    #[cfg(any(test, feature = "image"))]
    pub(crate) fn canvas_image_state(&self, node: NodeId) -> CanvasImageState {
        let requests = self.requests.borrow();
        let Some(request) = requests.get(&node) else {
            return CanvasImageState::Unavailable;
        };
        match request.current.state {
            RequestState::Broken => CanvasImageState::Broken,
            RequestState::Available => match request.current.image.as_ref().filter(|image| image.is_valid()) {
                Some(NodeBitmap::Lazy(lazy)) if lazy.is_known_corrupt() => CanvasImageState::Broken,
                Some(image) => CanvasImageState::Available(image.clone()),
                None => CanvasImageState::Unavailable,
            },
            RequestState::Unavailable | RequestState::Loading => CanvasImageState::Unavailable,
        }
    }

    /// Whether the node's available image may be read back, without decoding it.
    #[cfg(any(test, feature = "image"))]
    pub(crate) fn canvas_image_origin_clean(&self, node: NodeId) -> bool {
        self.requests.borrow().get(&node).is_some_and(|request|
            request.current.state == RequestState::Available
                && request.current.origin_clean
                && request.current.image.as_ref().is_some_and(NodeBitmap::is_valid))
    }

    fn refresh_discovery(&self,document:&Document,base:&str) {
        let mut discovery = self.discovery.borrow_mut();
        let discovery = &mut *discovery;
        let key = (self.tree_generation.get(), document.node_count());
        let structure = self.structure_generation.get();
        if discovery.key != Some(key) && discovery.structure == Some(structure) && discovery.base == base {
            // Only sources were written or nodes were created: the images already known keep
            // their selection proof, so a page creating thousands of `Image`s stays linear.
            collect_image_nodes(document, &mut discovery.nodes);
            let mut requests = self.requests.borrow_mut();
            for &node in &discovery.nodes {
                if let std::collections::hash_map::Entry::Vacant(entry) = requests.entry(node) {
                    entry.insert(Box::default());
                    self.track_auto(document,node);
                    discovery.seen.insert(node);
                    self.mark_dirty(Some(node));
                }
            }
            discovery.key = Some(key);
            return;
        }
        if discovery.key != Some(key) || discovery.base != base {
            discovery.structure = Some(structure);
            collect_image_nodes(document, &mut discovery.nodes);
            discovery.seen.clear();
            discovery.seen.extend(discovery.nodes.iter().copied());
            discovery.stale.clear();
            for &node in self.requests.borrow().keys() {
                if is_retained_image_owner(document, node) {
                    if discovery.seen.insert(node) {
                        discovery.nodes.push(node);
                    }
                } else {
                    discovery.stale.push(node);
                }
            }
            lumen_common::fasthash::shrink_sparse_set(&mut discovery.seen);
            if !discovery.stale.is_empty() {
                let mut requests = self.requests.borrow_mut();
                for node in discovery.stale.drain(..) {
                    requests.remove(&node);
                }
                lumen_common::fasthash::shrink_sparse(&mut requests);
            }
            let base_changed=discovery.base!=base;
            let mut requests=self.requests.borrow_mut();
            for &node in &discovery.nodes {
                let request=requests.entry(node).or_default();
                self.track_auto(document,node);
                // Rediscovery invalidates the observation proof, without
                // turning unrelated tree changes into new load events.
                request.observed_version=None;
                // A base URL change is not a relevant mutation: a request that already
                // produced an image keeps its URL, only one that has not loaded yet follows the new base.
                if base_changed && request.selected_source.is_some() && request.current.state==RequestState::Unavailable
                    && lumen_html::forms::html_element_local_name(document,node)!=Some("input"){request.selection_dirty=true;}
            }
            self.mark_dirty(None);
            discovery.key = Some(key);
            discovery.base.clear();
            discovery.base.push_str(base);
        }
    }

    /// A fresh frame is needed only for actual auto-size consumers after an
    /// input epoch change. Discover first, so a static first image is measured
    /// before its first source is selected, using the existing discovery cache.
    pub(crate) fn needs_auto_layout(&self,session:&lumen_html::session::RenderSession,base:&str)->bool {
        self.refresh_discovery(session.document(),base);
        let epoch=(session.document().version(),session.frame_id(),self.requests.borrow().len(),self.tree_generation.get());
        if self.auto_inputs_epoch.get()==Some(epoch)
            &&self.selection_environment.get().is_some_and(|(environment,_)|environment==session.media_environment()){return false;}
        let requests=self.requests.borrow();
        self.auto_nodes.borrow().iter().any(|&node|requests.contains_key(&node)&&session.document().is_connected_element(node)
            &&lumen_html::responsive_images::allows_auto_sizes(session.document(),node))
    }

    pub(crate) fn queue_completions(
        &self,
        document: &Document,
        base: &str,
    ) -> Vec<QueuedImageEvent> {
        self.refresh_discovery(document,base);
        self.synchronize_dirty(document,base);

        let resolver = self.resolver.borrow().clone();
        let resolver_generation = resolver.as_ref().map_or(0, |resolver| resolver.generation());
        let scan = self.needs_scan.get()
            || (self.loading_remaining.get()
                && (resolver_generation == 0
                    || self.polled_generation.get() != Some(resolver_generation)));
        if !scan {
            return Vec::new();
        }
        self.needs_scan.set(false);
        self.polled_generation.set(Some(resolver_generation));
        let mut still_loading = false;

        let mut queued = Vec::new();
        let mut discovery = self.discovery.borrow_mut();
        discovery.pending.clear();
        let mut requests = self.requests.borrow_mut();
        self.active.borrow_mut().retain(|&node| {
            let Some(request) = requests.get_mut(&node) else {
                return false;
            };
            if let Some(kind) = request.ready_event.take() {
                queued.push(QueuedImageEvent {
                    node,
                    generation: request.selection_generation,
                    captured_input:false,
                    input_task:None,
                    kind,
                });
            }
            let selected = request
                .pending()
                .or_else(|| {
                    (request.current.state == RequestState::Loading).then_some(&request.current)
                });
            if let (Some(selected), Some(flight)) = (selected, request.flight.as_deref()) {
                discovery.pending.push(PendingLoad {
                    node,
                    generation: selected.generation,
                    current_src: selected.current_src.clone(),
                    base: request.base.clone(),
                    force_error: flight.load.force_error,
                    response_policy:flight.load.response_policy.clone(),
                    parameters:flight.load.parameters,
                });
            }
            request.is_loading()
        });
        drop(requests);
        for PendingLoad {
            node,
            generation,
            current_src,
            base,
            force_error,
            response_policy,
            parameters,
        } in discovery.pending.drain(..)
        {
            let state=self.resolve_request(resolver.as_deref(),node,&base,&current_src,force_error,response_policy.as_ref(),parameters);
            let (image, kind) = match completed_bitmap(state) {
                Some(Some(image)) => (Some(image), ImageEventKind::Load),
                None => {
                    still_loading = true;
                    continue;
                }
                Some(None) => (None, ImageEventKind::Error),
            };
            let intrinsic=decoded_intrinsic(resolver.as_deref(),node,image.as_ref());
            let origin_clean = image.is_some() && (current_src.starts_with("blob:") || resolver
                .as_ref()
                .is_some_and(|resolver| resolver.node_origin_clean(node, &base, &current_src)));
            let mut requests = self.requests.borrow_mut();
            let Some(request) = requests.get_mut(&node) else {
                continue;
            };
            let completed = if request
                .pending()
                .is_some_and(|pending| pending.generation == generation)
            {
                let flight = request.flight.take().expect("pending request checked");
                let mut completed = flight.pending.expect("pending request checked");
                complete_request(&mut completed, image, intrinsic, kind, origin_clean);
                request.current = completed;
                true
            } else if request.current.generation == generation
                && request.current.state == RequestState::Loading
            {
                complete_request(&mut request.current, image, intrinsic, kind, origin_clean);
                request.flight = None;
                true
            } else {
                false
            };
            if completed {
                if request.environment_dirty {self.mark_dirty(None);self.mark_scan_needed();}
                self.stage_current_image(request, node);
                queued.push(QueuedImageEvent {
                    node,
                    generation: request.selection_generation,
                    captured_input:false,
                    input_task:None,
                    kind,
                });
            }
        }
        drop(discovery);
        let mut input_fetches=self.input_fetches.borrow_mut();
        if let Some(fetches)=input_fetches.as_mut() {
            for (index,slot) in fetches.records.as_mut_slice().iter_mut().enumerate() {
                if slot.completed_node.is_some(){continue;}
                let Some(fetch)=slot.fetch.as_ref()else{continue};
                let state=self.resolve_request(resolver.as_deref(),fetch.node,fetch.base.as_str(),
                    &fetch.request.current_src,fetch.load.force_error,fetch.load.response_policy.as_ref(),fetch.load.parameters);
                let (image,kind)=match completed_bitmap(state) {
                    None=>{still_loading=true;continue;}
                    Some(Some(image))=>(Some(image),ImageEventKind::Load),
                    Some(None)=>(None,ImageEventKind::Error),
                };
                let fetch=slot.fetch.as_mut().expect("completed input fetch checked");
                slot.completed_node=Some(fetch.node);
                let intrinsic=decoded_intrinsic(resolver.as_deref(),fetch.node,image.as_ref());
                let origin_clean=image.is_some()&&(fetch.request.current_src.starts_with("blob:")||resolver.as_ref().is_some_and(|resolver|
                    resolver.node_origin_clean(fetch.node,fetch.base.as_str(),&fetch.request.current_src)));
                let generation=fetch.request.generation;
                complete_request(&mut fetch.request,image,intrinsic,kind,origin_clean);
                fetch.load.response_policy=None;fetch.load.force_error=false;
                queued.push(QueuedImageEvent{node:fetch.node,generation,captured_input:true,kind,input_task:core::num::NonZeroUsize::new(index+1)});
            }
        }
        if input_fetches.as_ref().is_some_and(|fetches|fetches.outstanding==0) {
            *input_fetches=None;
        }
        if !still_loading {
            self.release_burst_capacity();
        }
        self.loading_remaining.set(still_loading);
        queued
    }

    fn release_burst_capacity(&self) {
        let mut discovery=self.discovery.borrow_mut();
        if discovery.pending.capacity()>=1024 {discovery.pending.shrink_to(0);}
        lumen_common::fasthash::shrink_sparse_set(&mut self.active.borrow_mut());
    }

    /// The `blob:` sources of loading requests, after applying pending source changes.
    pub(crate) fn pending_blob_sources(&self,document:&Document,base:&str)->Vec<String> {
        self.refresh_discovery(document,base);
        self.synchronize_dirty(document,base);
        let mut sources=Vec::new();let mut seen=std::collections::HashSet::new();
        let requests=self.requests.borrow();
        self.active.borrow_mut().retain(|node| {
            let Some(request)=requests.get(node) else {return false};
            let loading=request.pending().into_iter().chain(std::iter::once(&request.current))
                .filter(|image|image.state==RequestState::Loading&&image.current_src.starts_with("blob:"));
            for image in loading {
                if seen.insert(&*image.current_src) {sources.push(image.current_src.to_string());}
            }
            request.is_loading()||request.ready_event.is_some()
        });
        sources
    }

    pub(crate) fn provide_blob_image(&self,source:String,state:ImageState) {
        self.blob_images.borrow_mut().insert(source,state);
    }

    pub(crate) fn clear_blob_images(&self) {
        let mut images=self.blob_images.borrow_mut();
        images.clear();
        if !self.loading_remaining.get() && images.capacity()>=1024 {images.shrink_to_fit();}
    }

    fn resolve_request(&self,resolver:Option<&dyn ImageResolver>,node:NodeId,base:&str,source:&str,
        force_error:bool,response_policy:Option<&ResponsePolicy>,parameters:lumen_html::layout::ImageRequestParameters)->ImageState {
        if !force_error&&source.starts_with("blob:") {
            return self.blob_images.borrow().get(source).cloned().unwrap_or(ImageState::Pending);
        }
        // One provider/response-policy authority for img and input requests.
        let state=if force_error {ImageState::Failed}else{
            resolver.map_or(ImageState::Failed,|resolver|resolver.resolve_image_request(node,base,source,parameters))
        };
        if !force_error&&!matches!(state,ImageState::Pending) {
            let metadata=resolver.and_then(|resolver|resolver.response_metadata(node,base,source));
            if metadata.zip(response_policy).is_some_and(|(metadata,policy)|
                self.record_policy_decision(policy(source,&metadata.final_url,metadata.redirect_count))) {
                return ImageState::Failed;
            }
        }
        state
    }

    fn mark_scan_needed(&self) {
        self.needs_scan.set(true);
        self.loading_remaining.set(true);
    }

    pub(crate) fn is_loading(&self,node:NodeId)->bool {
        self.requests.borrow().get(&node).is_some_and(|request|
            request.input_loading!=0 || request.is_loading())
    }

    pub(crate) fn take_pending_scratch(&self)->Vec<NodeId> {
        let mut nodes=std::mem::take(&mut *self.pending_scratch.borrow_mut());
        nodes.clear();self.append_pending_nodes(&mut nodes);nodes
    }
    pub(crate) fn return_pending_scratch(&self,scratch:Vec<NodeId>) {
        *self.pending_scratch.borrow_mut()=scratch;
    }
    fn append_pending_nodes(&self,nodes:&mut Vec<NodeId>) {
        let requests=self.requests.borrow();
        nodes.extend(self.active.borrow().iter().filter(|node|requests.get(node).is_some_and(|request|request.is_loading())).copied());
        if let Some(fetches)=self.input_fetches.borrow().as_ref() {
            nodes.extend(fetches.records.as_slice().iter().filter_map(|slot|slot.completed_node.or_else(||slot.fetch.as_ref().map(|fetch|fetch.node))));
        }
        nodes.sort_unstable_by_key(|node|node.key());nodes.dedup();
    }
    pub(crate) fn pending_nodes(&self)->Vec<NodeId> {
        let mut nodes=Vec::new();self.append_pending_nodes(&mut nodes);nodes
    }

    pub(crate) fn take_input_completion(&self,index:usize)->Option<InputCompletion> {
        let mut arena=self.input_fetches.borrow_mut();
        let slot=arena.as_mut()?.records.as_mut_slice().get_mut(index)?;
        slot.completed_node?;
        let fetch=slot.fetch.take()?;
        Some(InputCompletion {request:fetch.request,_source:fetch._source})
    }
    pub(crate) fn finish_input_completion_task(&self,index:usize)->Option<NodeId> {
        let mut arena=self.input_fetches.borrow_mut();
        let fetches=arena.as_mut()?;
        let slot=fetches.records.as_mut_slice().get_mut(index)?;
        let node=slot.completed_node.take()?;
        slot.fetch=None;
        slot.next_free=fetches.free;fetches.free=Some(index);
        fetches.outstanding-=1;
        if fetches.outstanding==0 {*arena=None;}
        Some(node)
    }
    pub(crate) fn finish_input_retention(&self,node:NodeId) {
        if let Some(request)=self.requests.borrow_mut().get_mut(&node) {
            request.input_loading=request.input_loading.saturating_sub(1);
        }
    }

    pub(crate) fn commit_input_completion(&self,node:NodeId,completion:InputCompletion) {
        let mut requests=self.requests.borrow_mut();
        let Some(request)=requests.get_mut(&node)else{return};
        if request.selection_generation==completion.request.generation {
            request.current=completion.request;
            if request.flight.as_ref().is_some_and(|flight|flight.pending.is_none()){request.flight=None;}
            request.input_represents_current=Some(request.current.state==RequestState::Available);
            self.stage_current_image(request,node);
        }
    }

    pub(crate) fn completion_is_current(&self, node: NodeId, generation: u64) -> bool {
        self.requests.borrow().get(&node).is_some_and(|request| {
            request.selection_generation == generation
                && request.current.event_queued
                && matches!(
                    request.current.state,
                    RequestState::Available | RequestState::Broken
                )
        })
    }

    pub(crate) fn adopt_nodes_into(&self, target: &Self, mapping: &[(NodeId, NodeId)]) {
        let mut source = self.requests.borrow_mut();
        let mut destination = target.requests.borrow_mut();
        for &(old, new) in mapping {
            let request=source.remove(&old);
            destination.remove(&new);
            self.bitmap_updates.borrow_mut().remove(&old);
            if let Some(mut request)=request.filter(|request|request.input_represents_current.is_some()) {
                target.next_generation.set(target.next_generation.get().max(request.selection_generation)
                    .max(request.current.generation));
                // Fetch clients stay in their original loader; the selected
                // image follows the node through maintained adoption mapping.
                request.observed_version=None;
                request.published_key=0;
                target.stage_current_image(&mut request,new);
                if request.is_loading()||request.ready_event.is_some() {target.active.borrow_mut().insert(new);}
                destination.insert(new,request);
            }
        }
        self.bump_tree_generation();
        target.bump_tree_generation();
    }

    fn bump_tree_generation(&self) {
        self.tree_generation
            .set(self.tree_generation.get().wrapping_add(1));
        self.structure_generation
            .set(self.structure_generation.get().wrapping_add(1));
    }

    fn allocate_generation(&self) -> u64 {
        let next = self.next_generation.get().wrapping_add(1).max(1);
        self.next_generation.set(next);
        next
    }
}

pub(crate) fn natural_dimension(value:f64)->u32 {
    if !value.is_finite()||value==0.0{return 0;}
    value.trunc().rem_euclid(4294967296.0) as u32
}

/// `None` while pending; otherwise the usable bitmap, or `None` inside for a failed or empty one.
fn completed_bitmap(state:ImageState)->Option<Option<NodeBitmap>> {
    let bitmap=match state {
        ImageState::Pending=>return None,
        ImageState::Ready(image)=>NodeBitmap::Decoded(image),
        ImageState::Lazy(lazy)=>NodeBitmap::Lazy(lazy),
        ImageState::Failed=>return Some(None),
    };
    Some(bitmap.is_valid().then_some(bitmap))
}

/// Only decoded pixels can carry resolver-defined natural sizes (SVG); lazy ones are plain rasters.
fn decoded_intrinsic(resolver:Option<&dyn ImageResolver>,node:NodeId,image:Option<&NodeBitmap>)->Option<lumen_html::object::IntrinsicSize> {
    let NodeBitmap::Decoded(image)=image? else{return None};
    resolver?.node_image_intrinsic_size(node,image,lumen_html::css::UsedColorScheme::Light)
}

fn complete_request(
    request: &mut ImageRequest,
    image: Option<NodeBitmap>,
    intrinsic:Option<lumen_html::object::IntrinsicSize>,
    kind: ImageEventKind,
    origin_clean: bool,
) {
    request.image = image;
    request.intrinsic=intrinsic.map(Box::new);
    request.state = if kind == ImageEventKind::Load {
        RequestState::Available
    } else {
        RequestState::Broken
    };
    request.event_queued = true;
    request.origin_clean = origin_clean;
}

/// Every change of the published image or metadata comes with a new request generation, except
/// the density of a re-applied source, which is part of the key.
fn publication_key(current:&ImageRequest,hidden:bool)->u64 {
    let mut hasher=lumen_common::fasthash::FxHasher::default();
    std::hash::Hasher::write_u64(&mut hasher,current.generation);
    std::hash::Hasher::write_u64(&mut hasher,current.density.to_bits());
    std::hash::Hasher::write_u8(&mut hasher,u8::from(hidden)|u8::from(current.image.is_some())<<1);
    std::hash::Hasher::finish(&hasher).max(1)
}

fn input_mutation_nodes<'a>(document:&'a Document,mutation:&'a ObservedMutation)->impl Iterator<Item=NodeId>+'a {
    let attribute=matches!(&mutation.kind,ObservedKind::Attribute{name,namespace_uri,..}
        if namespace_uri.is_none()&&(name.eq_ignore_ascii_case("src")||name.eq_ignore_ascii_case("type")));
    std::iter::once(mutation.target).filter(move |_|attribute).chain(
        mutation.kind.added_nodes().flat_map(move |root|std::iter::successors(Some(root),move |node|
            lumen_html::selector::next_shadow_including_descendant(document,root,*node).ok().flatten())))
        .filter(move |node|lumen_html::forms::html_element_local_name(document,*node)==Some("input")
            &&lumen_html::forms::input_type_state(document,*node)=="image")
}

fn collect_image_nodes(document: &Document, images: &mut Vec<NodeId>) {
    images.clear();
    let root = document.root();
    let mut current = Some(root);
    while let Some(node) = current {
        if is_html_image(document, node) {
            images.push(node);
        }
        current = lumen_html::selector::next_shadow_including_descendant(document, root, node)
            .ok()
            .flatten();
    }
}

fn image_source(document: &Document, node: NodeId) -> Option<Option<String>> {
    is_html_image(document,node).then(||document.get_attribute_ns(node,None,"src").ok().flatten())
}

fn image_crossorigin(document: &Document, node: NodeId) -> Option<bool> {
    if lumen_html::forms::html_element_local_name(document,node)!=Some("img") { return None; }
    document.get_attribute_ns(node,None,"crossorigin").ok().flatten()
        .map(|value|crossorigin_state(Some(value.as_str())).unwrap_or(false))
}

fn crossorigin_state(value: Option<&str>) -> Option<bool> {
    value.map(|value| value.eq_ignore_ascii_case("use-credentials"))
}

fn is_retained_image_owner(document:&Document,node:NodeId)->bool {
    matches!(lumen_html::forms::html_element_local_name(document,node),Some("img"|"input"))
}
fn is_html_image(document: &Document, node: NodeId) -> bool {
    match lumen_html::forms::html_element_local_name(document,node) {
        Some("img")=>true,
        Some("input")=>lumen_html::forms::input_type_state(document,node)=="image",
        _=>false,
    }
}

pub(crate) fn resolved_url(source: &str, base: &str) -> String {
    lumen_common::url::parse(source, Some(base))
        .map(|url| url.href())
        .unwrap_or_default()
}

#[cfg(test)]
mod responsive_request_tests {
    use super::*;
    use lumen_html::paint::ImageData;
    #[test]
    fn specification_canvas_source_dimensions_precede_webidl_projection() {
        let document=lumen_html::html::parse("<img src='actual.png'>",16).unwrap();
        let node=lumen_html::selector::query_selector(&document,document.root(),"img").unwrap().unwrap();
        let loader=ImageLoader::default();let base="https://images.test/page.html";
        loader.snapshot(&document,node,base,lumen_html::css::UsedColorScheme::Light);
        {
            let mut requests=loader.requests.borrow_mut();let request=requests.get_mut(&node).unwrap();
            request.current.state=RequestState::Available;request.current.density=4.0;
            request.current.image=Some(NodeBitmap::Decoded(Arc::new(ImageData{width:2,height:2,pixels:vec![0,128,0,255].repeat(4)})));
        }
        let snapshot=loader.snapshot(&document,node,base,lumen_html::css::UsedColorScheme::Light);
        assert_eq!(snapshot.natural_size,Some((0.5,0.5)));
        assert_eq!((snapshot.natural_width,snapshot.natural_height),(0,0));
    }

    #[test]
    fn auto_size_tracking_covers_only_sizes_auto_images() {
        let document=lumen_html::html::parse("<!doctype html><body><img src='plain.png'><img loading=lazy sizes=auto srcset='a.png 400w'><img loading=lazy srcset='b.png 400w'></body>",32).unwrap();
        let session=lumen_html::session::RenderSession::new(document);
        let loader=ImageLoader::default();
        assert!(loader.needs_auto_layout(&session,"https://images.test/page.html"));
        assert_eq!(loader.requests.borrow().len(),3);
        assert_eq!(loader.auto_nodes.borrow().len(),1);
    }

    #[test]
    fn specification_same_pending_url_preserves_prepared_density() {
        let loader=ImageLoader::default();let document=Document::new(8);let node=document.root();
        let mut request=Request::default();
        request.current.state=RequestState::Available;
        request.current.current_src=Arc::from("https://images.test/old.png");
        loader.select_source(&mut request,node,Some(String::from("next.png")),2.0,None,"https://images.test/page.html",false);
        let generation=request.pending().unwrap().generation;
        loader.select_source(&mut request,node,Some(String::from("next.png")),4.0,None,"https://images.test/page.html",false);
        let pending=request.pending().unwrap();
        assert_eq!(pending.generation,generation);
        assert_eq!(pending.density,2.0);
        assert_eq!(request.selected_density,Some(4.0));
        assert_eq!(request.current.density,1.0);
    }
    #[cfg(feature = "bundled-fonts")]
    #[test]
    fn specification_first_discovered_auto_image_uses_fresh_frame_and_warm_epoch() {
        let document=lumen_html::html::parse("<!doctype html><body><img loading=lazy sizes=auto srcset='actual.png 400w' style='width:200px;height:100px;border:10px solid;padding:10px'></body>",32).unwrap();
        let mut session=lumen_html::session::RenderSession::new(document);
        let loader=ImageLoader::default();let base="https://images.test/page.html";
        assert!(loader.needs_auto_layout(&session,base));
        assert_eq!(loader.requests.borrow().len(),1,"discovery precedes the first selection");
        session.display_list(600,400,crate::canvas::canvas_fallback_fonts()).unwrap();
        loader.configure_selection(&mut session,1.0,base);
        loader.synchronize_dirty(session.document(),base);
        let node=*loader.requests.borrow().keys().next().unwrap();
        assert_eq!(loader.requests.borrow()[&node].auto_width,Some(200.0),"source size uses content width, excluding the actual box edges");
        assert_eq!(loader.requests.borrow()[&node].current.density,2.0);
        assert!(!loader.needs_auto_layout(&session,base),"warm owner inputs reuse their frame epoch");
        session.document_mut().set_attribute(node,"style","width:100px;height:100px").unwrap();
        assert!(loader.needs_auto_layout(&session,base),"style mutation requires a fresh frame");
        session.display_list(600,400,crate::canvas::canvas_fallback_fonts()).unwrap();
        loader.configure_selection(&mut session,1.0,base);
        assert_eq!(loader.requests.borrow()[&node].auto_width,Some(100.0));
    }

    #[test]
    fn completion_passes_visit_only_loading_requests() {
        let document=lumen_html::html::parse("<img src='blob:a'><img src='blob:b'><img src='plain.png'>",16).unwrap();
        let loader=ImageLoader::default();let base="https://images.test/page.html";
        let mut nodes=Vec::new();collect_image_nodes(&document,&mut nodes);
        for &node in &nodes {loader.snapshot(&document,node,base,lumen_html::css::UsedColorScheme::Light);}
        assert_eq!(loader.active.borrow().len(),3);
        let mut sources=loader.pending_blob_sources(&document,base);sources.sort();
        assert_eq!(sources,vec!["blob:a".to_string(),"blob:b".to_string()]);
        assert_eq!(loader.pending_nodes().len(),3);
        assert_eq!(loader.queue_completions(&document,base).len(),1,"only the resolver-less plain source settles; blob sources wait to be provided");
        for source in sources {loader.provide_blob_image(source,ImageState::Failed);}
        assert_eq!(loader.queue_completions(&document,base).len(),2);
        assert!(loader.pending_blob_sources(&document,base).is_empty());
        assert!(loader.active.borrow().is_empty(),"settled requests leave the active set");
        assert!(loader.pending_nodes().is_empty());
    }
    #[test]
    fn per_image_request_state_stays_slim() {
        assert!(core::mem::size_of::<Request>() <= 192, "{}", core::mem::size_of::<Request>());
        assert!(core::mem::size_of::<ImageRequest>() <= 72, "{}", core::mem::size_of::<ImageRequest>());
        let document=lumen_html::html::parse("<img src='a.png'><img src='b.png'>",16).unwrap();
        let loader=ImageLoader::default();let base="https://images.test/page.html";
        let mut nodes=Vec::new();collect_image_nodes(&document,&mut nodes);
        for &node in &nodes {loader.snapshot(&document,node,base,lumen_html::css::UsedColorScheme::Light);}
        let requests=loader.requests.borrow();
        let bases:Vec<_>=requests.values().map(|request|request.base.clone()).collect();
        assert_eq!(bases.len(),2);
        assert!(Rc::ptr_eq(&bases[0],&bases[1]),"requests share one base allocation");
        assert_eq!(&*bases[0],base);
    }

    #[test]
    fn default_requests_share_empty_source_and_base() {
        let (first,second)=(Request::default(),Request::default());
        assert!(Arc::ptr_eq(&first.current.current_src,&second.current.current_src));
        assert!(Rc::ptr_eq(&first.base,&second.base));
    }

    #[test]
    fn settled_request_releases_load_state_and_reloads_on_source_reset() {
        let document=lumen_html::html::parse("<img src='blob:a'>",16).unwrap();
        let loader=ImageLoader::default();let base="https://images.test/page.html";
        let scheme=lumen_html::css::UsedColorScheme::Light;
        let node=lumen_html::selector::query_selector(&document,document.root(),"img").unwrap().unwrap();
        loader.snapshot(&document,node,base,scheme);
        assert!(!loader.snapshot(&document,node,base,scheme).complete);
        loader.provide_blob_image("blob:a".to_string(),ImageState::Ready(Arc::new(lumen_html::paint::ImageData{width:2,height:2,pixels:vec![0,128,0,255].repeat(4)})));
        let events=loader.queue_completions(&document,base);
        assert_eq!(events.len(),1);assert_eq!(events[0].kind,ImageEventKind::Load);
        let snapshot=loader.snapshot(&document,node,base,scheme);
        assert!(snapshot.complete);assert_eq!(snapshot.current_src,"blob:a");assert_eq!((snapshot.natural_width,snapshot.natural_height),(2,2));
        {
            let requests=loader.requests.borrow();let request=&requests[&node];
            assert!(request.flight.is_none());
        }
        loader.note_source_change(&document,node);
        let snapshot=loader.snapshot(&document,node,base,scheme);
        assert!(snapshot.complete,"the available image stays usable while the source is re-applied");
        let events=loader.queue_completions(&document,base);
        assert_eq!(events.len(),1,"re-setting the source queues its own load event");
        assert_eq!(events[0].kind,ImageEventKind::Load);
        assert_eq!(loader.snapshot(&document,node,base,scheme).natural_width,2);
    }

    const PIXELS:fn()->ImageState=||ImageState::Ready(Arc::new(lumen_html::paint::ImageData{width:2,height:2,pixels:vec![0,128,0,255].repeat(4)}));
    const SCHEME:lumen_html::css::UsedColorScheme=lumen_html::css::UsedColorScheme::Light;
    const BASE:&str="https://images.test/page.html";

    fn settled_image(source:&str,state:ImageState)->(Document,NodeId,ImageLoader) {
        let document=lumen_html::html::parse(&format!("<img src='{source}'>"),16).unwrap();
        let node=lumen_html::selector::query_selector(&document,document.root(),"img").unwrap().unwrap();
        let loader=ImageLoader::default();
        loader.snapshot(&document,node,BASE,SCHEME);
        loader.provide_blob_image(source.to_string(),state);
        assert_eq!(loader.queue_completions(&document,BASE).len(),1);
        (document,node,loader)
    }

    #[test]
    fn settled_image_drops_in_flight_state() {
        let (document,node,loader)=settled_image("blob:a",PIXELS());
        assert!(loader.requests.borrow()[&node].flight.is_none());
        let snapshot=loader.snapshot(&document,node,BASE,SCHEME);
        assert!(snapshot.complete);assert_eq!(snapshot.current_src,"blob:a");assert_eq!(snapshot.natural_size,Some((2.0,2.0)));
        assert!(!loader.is_loading(node));
    }

    #[test]
    fn resetting_same_source_after_settle_fires_load_and_stays_complete() {
        let (document,node,loader)=settled_image("blob:a",PIXELS());
        loader.note_source_change(&document,node);
        assert!(loader.snapshot(&document,node,BASE,SCHEME).complete);
        assert!(loader.requests.borrow()[&node].flight.is_none(),"the available image is reused without a fetch");
        let events=loader.queue_completions(&document,BASE);
        assert_eq!(events.len(),1);assert_eq!(events[0].kind,ImageEventKind::Load);
        assert!(matches!(loader.canvas_image_state(node),CanvasImageState::Available(_)));
    }

    #[test]
    fn new_source_after_settle_allocates_flight_and_switches_when_loaded() {
        let (mut document,node,loader)=settled_image("blob:a",PIXELS());
        document.set_attribute(node,"src","blob:b").unwrap();
        loader.note_source_change(&document,node);
        let snapshot=loader.snapshot(&document,node,BASE,SCHEME);
        assert!(!snapshot.complete);assert_eq!(snapshot.current_src,"blob:a","the current image stays until the pending one loads");
        assert!(loader.requests.borrow()[&node].flight.as_ref().is_some_and(|flight|flight.pending.is_some()));
        assert!(matches!(loader.canvas_image_state(node),CanvasImageState::Available(_)));
        loader.provide_blob_image("blob:b".to_string(),PIXELS());
        let events=loader.queue_completions(&document,BASE);
        assert_eq!(events.len(),1);assert_eq!(events[0].kind,ImageEventKind::Load);
        let snapshot=loader.snapshot(&document,node,BASE,SCHEME);
        assert!(snapshot.complete);assert_eq!(snapshot.current_src,"blob:b");
        assert!(loader.requests.borrow()[&node].flight.is_none());
    }

    #[test]
    fn failed_load_settles_broken_without_in_flight_state() {
        let (document,node,loader)=settled_image("blob:a",ImageState::Failed);
        assert!(loader.requests.borrow()[&node].flight.is_none());
        let snapshot=loader.snapshot(&document,node,BASE,SCHEME);
        assert!(snapshot.complete);assert_eq!(snapshot.current_src,"blob:a");assert_eq!((snapshot.natural_width,snapshot.natural_height),(0,0));
        assert!(matches!(loader.canvas_image_state(node),CanvasImageState::Broken));
        assert_eq!(loader.decode_outcome(&document,node,BASE),Some(false));
    }

    #[test]
    fn unchanged_publication_is_suppressed_after_settle() {
        let (document,node,loader)=settled_image("blob:a",PIXELS());
        assert_eq!(loader.take_bitmap_updates().len(),1);
        loader.note_source_change(&document,node);
        loader.snapshot(&document,node,BASE,SCHEME);
        assert!(loader.take_bitmap_updates().is_empty(),"re-applying the same available image republishes nothing");
    }
}
