//! The objects a VST3 host hands to plugins: IHostApplication, IComponentHandler, IBStream,
//! IMessage / IAttributeList and IParameterChanges. (From the upstream's live host.)
//!
//! Plugins call them, some while a call into the plugin is still running, so they never panic
//! (that would end the process), never hold a borrow across a call back into the plugin, check
//! every pointer, and own no plugin object.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_void, CStr, CString};
use std::ptr;

use vst3::Steinberg::Vst::IAttributeList_::AttrID;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComWrapper, Interface};

/// Copy text into a fixed UTF-16 buffer, always NUL-terminated.
fn put_wide(src: &str, dst: &mut [u16]) {
    let Some(last) = dst.len().checked_sub(1) else { return };
    let mut n = 0;
    for (d, s) in dst[..last].iter_mut().zip(src.encode_utf16()) {
        *d = s;
        n += 1;
    }
    dst[n] = 0;
}

/// Is the id behind this pointer that interface's? Null-safe.
unsafe fn is_id(p: *const TUID, iid: &[u8; 16]) -> bool { !p.is_null() && (*p).iter().zip(iid).all(|(a, b)| *a as u8 == *b) }

pub struct HostApplication;

impl Class for HostApplication {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for HostApplication {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() { return kInvalidArgument; }
        put_wide("tapehand", &mut *name);
        kResultOk
    }

    unsafe fn createInstance(&self, cid: *mut TUID, iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        if obj.is_null() { return kInvalidArgument; }
        *obj = ptr::null_mut();
        let want = |i: &[u8; 16]| is_id(cid, i) && (is_id(iid, i) || is_id(iid, &FUnknown::IID));
        let made = if want(&IMessage::IID) {
            ComWrapper::new(HostMessage::new()).to_com_ptr::<IMessage>().map(|p| p.into_raw() as *mut c_void)
        } else if want(&IAttributeList::IID) {
            ComWrapper::new(HostAttributeList::new()).to_com_ptr::<IAttributeList>().map(|p| p.into_raw() as *mut c_void)
        } else {
            None
        };
        match made {
            Some(p) => { *obj = p; kResultOk }
            None => kResultFalse,
        }
    }
}

/// Nobody edits by hand here, so there is nothing to note; a change of latency is seen because
/// it is asked for after everything is set.
pub struct ComponentHandler {
    params_dirty: Cell<bool>,
}

impl ComponentHandler {
    pub fn new() -> Self { Self { params_dirty: Cell::new(false) } }
    pub fn take_params_dirty(&self) -> bool { self.params_dirty.replace(false) }
}

impl Class for ComponentHandler {
    type Interfaces = (IComponentHandler, IComponentHandler2);
}

impl IComponentHandlerTrait for ComponentHandler {
    unsafe fn beginEdit(&self, _: ParamID) -> tresult { kResultOk }
    unsafe fn performEdit(&self, _: ParamID, _: ParamValue) -> tresult { kResultOk }
    unsafe fn endEdit(&self, _: ParamID) -> tresult { kResultOk }
    unsafe fn restartComponent(&self, _: int32) -> tresult {
        self.params_dirty.set(true);
        kResultOk
    }
}

impl IComponentHandler2Trait for ComponentHandler {
    unsafe fn setDirty(&self, _: TBool) -> tresult { kResultOk }
    unsafe fn requestOpenEditor(&self, _: FIDString) -> tresult { kNotImplemented }
    unsafe fn startGroupEdit(&self) -> tresult { kResultOk }
    unsafe fn finishGroupEdit(&self) -> tresult { kResultOk }
}

/// An IBStream in memory.
pub struct MemoryStream {
    data: RefCell<Vec<u8>>,
    pos: Cell<usize>,
}

impl MemoryStream {
    pub fn new(data: Vec<u8>) -> Self {
        MemoryStream { data: RefCell::new(data), pos: Cell::new(0) }
    }
    pub fn rewind(&self) {
        self.pos.set(0);
    }
}

impl Class for MemoryStream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for MemoryStream {
    unsafe fn read(&self, buffer: *mut c_void, num_bytes: int32, num_read: *mut int32) -> tresult {
        if !num_read.is_null() {
            *num_read = 0;
        }
        if num_bytes < 0 || (buffer.is_null() && num_bytes > 0) {
            return kInvalidArgument;
        }
        let data = self.data.borrow();
        let pos = self.pos.get().min(data.len());
        let n = (num_bytes as usize).min(data.len() - pos);
        if n > 0 {
            ptr::copy_nonoverlapping(data.as_ptr().add(pos), buffer as *mut u8, n);
        }
        self.pos.set(pos + n);
        if !num_read.is_null() {
            *num_read = n as int32;
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, num_bytes: int32, num_written: *mut int32) -> tresult {
        if !num_written.is_null() {
            *num_written = 0;
        }
        if num_bytes < 0 || (buffer.is_null() && num_bytes > 0) {
            return kInvalidArgument;
        }
        let n = num_bytes as usize;
        let mut data = self.data.borrow_mut();
        let pos = self.pos.get();
        if data.len() < pos + n {
            data.resize(pos + n, 0);
        }
        if n > 0 {
            ptr::copy_nonoverlapping(buffer as *const u8, data.as_mut_ptr().add(pos), n);
        }
        self.pos.set(pos + n);
        if !num_written.is_null() {
            *num_written = num_bytes;
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let len = self.data.borrow().len() as i64;
        let base = match mode {
            m if m == IBStream_::IStreamSeekMode_::kIBSeekSet as int32 => 0,
            m if m == IBStream_::IStreamSeekMode_::kIBSeekCur as int32 => self.pos.get() as i64,
            m if m == IBStream_::IStreamSeekMode_::kIBSeekEnd as int32 => len,
            _ => return kInvalidArgument,
        };
        let new = base.saturating_add(pos);
        if new < 0 {
            return kInvalidArgument;
        }
        self.pos.set(new as usize);
        if !result.is_null() {
            *result = new;
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        *pos = self.pos.get() as i64;
        kResultOk
    }
}


// What a plugin's two halves send each other.

enum Attr {
    Int(i64),
    Float(f64),
    Str(Vec<u16>), // NUL-terminated
    Bin(Vec<u8>),
}

pub struct HostAttributeList {
    map: RefCell<HashMap<Vec<u8>, Attr>>,
}

impl HostAttributeList {
    pub fn new() -> Self {
        HostAttributeList { map: RefCell::new(HashMap::new()) }
    }
}

unsafe fn attr_key(id: AttrID) -> Option<Vec<u8>> {
    if id.is_null() {
        None
    } else {
        Some(CStr::from_ptr(id).to_bytes().to_vec())
    }
}

impl Class for HostAttributeList {
    type Interfaces = (IAttributeList,);
}

impl IAttributeListTrait for HostAttributeList {
    unsafe fn setInt(&self, id: AttrID, value: int64) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        self.map.borrow_mut().insert(k, Attr::Int(value));
        kResultOk
    }
    unsafe fn getInt(&self, id: AttrID, value: *mut int64) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        if value.is_null() {
            return kInvalidArgument;
        }
        match self.map.borrow().get(&k) {
            Some(Attr::Int(v)) => {
                *value = *v;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        self.map.borrow_mut().insert(k, Attr::Float(value));
        kResultOk
    }
    unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        if value.is_null() {
            return kInvalidArgument;
        }
        match self.map.borrow().get(&k) {
            Some(Attr::Float(v)) => {
                *value = *v;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        if string.is_null() {
            return kInvalidArgument;
        }
        let mut v = Vec::new();
        let mut i = 0isize;
        while i < (1 << 20) {
            let c = *string.offset(i) as u16;
            if c == 0 {
                break;
            }
            v.push(c);
            i += 1;
        }
        v.push(0);
        self.map.borrow_mut().insert(k, Attr::Str(v));
        kResultOk
    }
    unsafe fn getString(&self, id: AttrID, string: *mut TChar, size_in_bytes: uint32) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        if string.is_null() {
            return kInvalidArgument;
        }
        let max_chars = (size_in_bytes as usize) / 2;
        if max_chars == 0 {
            return kInvalidArgument;
        }
        match self.map.borrow().get(&k) {
            Some(Attr::Str(v)) => {
                let n = v.len().min(max_chars); // v includes the NUL
                ptr::copy_nonoverlapping(v.as_ptr(), string as *mut u16, n);
                *string.add(n - 1) = 0;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setBinary(&self, id: AttrID, data: *const c_void, size_in_bytes: uint32) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        if data.is_null() && size_in_bytes > 0 {
            return kInvalidArgument;
        }
        let v = if size_in_bytes == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(data as *const u8, size_in_bytes as usize).to_vec()
        };
        self.map.borrow_mut().insert(k, Attr::Bin(v));
        kResultOk
    }
    unsafe fn getBinary(&self, id: AttrID, data: *mut *const c_void, size_in_bytes: *mut uint32) -> tresult {
        let Some(k) = attr_key(id) else { return kInvalidArgument };
        if data.is_null() || size_in_bytes.is_null() {
            return kInvalidArgument;
        }
        // The returned pointer stays valid until the attribute is replaced or the list dies.
        match self.map.borrow().get(&k) {
            Some(Attr::Bin(v)) => {
                *data = v.as_ptr() as *const c_void;
                *size_in_bytes = v.len() as uint32;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
}

pub struct HostMessage {
    id: RefCell<Option<CString>>,
    attrs: ComWrapper<HostAttributeList>,
}

impl HostMessage {
    pub fn new() -> Self {
        HostMessage { id: RefCell::new(None), attrs: ComWrapper::new(HostAttributeList::new()) }
    }
}

impl Class for HostMessage {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for HostMessage {
    unsafe fn getMessageID(&self) -> FIDString {
        match self.id.borrow().as_ref() {
            Some(s) => s.as_ptr(),
            None => ptr::null(),
        }
    }
    unsafe fn setMessageID(&self, id: FIDString) {
        let v = if id.is_null() { None } else { Some(CStr::from_ptr(id).to_owned()) };
        *self.id.borrow_mut() = v;
    }
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        // Borrowed pointer: owned by the message, the caller must not release it.
        self.attrs.as_com_ref::<IAttributeList>().map(|r| r.as_ptr()).unwrap_or(ptr::null_mut())
    }
}


/// The values of one parameter in a block.
pub struct ParamQueue {
    id: ParamID,
    points: RefCell<Vec<(int32, ParamValue)>>,
}

impl Class for ParamQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for ParamQueue {
    unsafe fn getParameterId(&self) -> ParamID { self.id }
    unsafe fn getPointCount(&self) -> int32 { self.points.borrow().len() as int32 }
    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        let Some(&(o, v)) = usize::try_from(index).ok().and_then(|i| self.points.borrow().get(i).copied()).as_ref() else { return kInvalidArgument };
        if !offset.is_null() { *offset = o; }
        if !value.is_null() { *value = v; }
        kResultOk
    }
    unsafe fn addPoint(&self, offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        let mut p = self.points.borrow_mut();
        p.push((offset, value));
        if !index.is_null() { *index = p.len() as int32 - 1; }
        kResultOk
    }
}

/// The parameter changes of a block, in or out.
#[derive(Default)]
pub struct ParamChanges {
    queues: RefCell<Vec<ComWrapper<ParamQueue>>>,
}

impl ParamChanges {
    /// One value per parameter, at the block's first sample.
    pub fn new(values: &[(u32, f64)]) -> Self {
        let q = |&(id, v): &(u32, f64)| ComWrapper::new(ParamQueue { id, points: RefCell::new(vec![(0, v)]) });
        ParamChanges { queues: RefCell::new(values.iter().map(q).collect()) }
    }
    pub fn clear(&self) { self.queues.borrow_mut().clear(); }
}

impl Class for ParamChanges {
    type Interfaces = (IParameterChanges,);
}

fn queue_ptr(q: &ComWrapper<ParamQueue>) -> *mut IParamValueQueue { q.as_com_ref::<IParamValueQueue>().map_or(ptr::null_mut(), |r| r.as_ptr()) }

impl IParameterChangesTrait for ParamChanges {
    unsafe fn getParameterCount(&self) -> int32 { self.queues.borrow().len() as int32 }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        // borrowed: it lives as long as this list
        usize::try_from(index).ok().and_then(|i| self.queues.borrow().get(i).map(queue_ptr)).unwrap_or(ptr::null_mut())
    }
    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        if id.is_null() { return ptr::null_mut(); }
        let mut q = self.queues.borrow_mut();
        let i = q.iter().position(|x| x.id == *id).unwrap_or_else(|| {
            q.push(ComWrapper::new(ParamQueue { id: *id, points: RefCell::default() }));
            q.len() - 1
        });
        if !index.is_null() { *index = i as int32; }
        queue_ptr(&q[i])
    }
}
