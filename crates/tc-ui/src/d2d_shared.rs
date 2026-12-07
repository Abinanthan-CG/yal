//! Shared thread-local Direct2D / DirectWrite factories and idle working-set reclamation.
//!
//! Keeping one lazily-initialized `ID2D1Factory` and `IDWriteFactory` per UI thread
//! avoids duplicating Direct2D/DirectWrite factory state across the Palette, Settings,
//! Onboarding, Capture Overlay, Lens Overlay, and HUD surfaces, while ensuring zero
//! GPU/Direct2D initialization occurs at process startup before the first render.

use std::cell::RefCell;

use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::System::Memory::{
    GetProcessHeap, HeapCompact, SetProcessWorkingSetSizeEx, HEAP_FLAGS,
    SETPROCESSWORKINGSETSIZEEX_FLAGS,
};
use windows::Win32::System::Threading::GetCurrentProcess;

thread_local! {
    static D2D_FACTORY: RefCell<Option<ID2D1Factory>> = const { RefCell::new(None) };
    static DWRITE_FACTORY: RefCell<Option<IDWriteFactory>> = const { RefCell::new(None) };
}

/// Lazily creates or clones the current thread's shared single-threaded Direct2D factory.
pub(crate) fn shared_d2d_factory() -> Result<ID2D1Factory, String> {
    D2D_FACTORY.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(existing) = guard.as_ref() {
            return Ok(existing.clone());
        }
        // SAFETY: Valid Direct2D factory creation with no external pointers.
        let factory: ID2D1Factory = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|error| format!("Direct2D could not start: {error}"))?
        };
        *guard = Some(factory.clone());
        Ok(factory)
    })
}

/// Lazily creates or clones the current thread's shared DirectWrite factory.
pub(crate) fn shared_dwrite_factory() -> Result<IDWriteFactory, String> {
    DWRITE_FACTORY.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(existing) = guard.as_ref() {
            return Ok(existing.clone());
        }
        // SAFETY: DirectWrite shared factory creation is self-contained.
        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|error| format!("DirectWrite could not start: {error}"))?
        };
        *guard = Some(dwrite.clone());
        Ok(dwrite)
    })
}

/// Compacts the process heap and advises Windows to trim unused pages from the
/// working set when UI surfaces hide or close.
pub(crate) fn trim_idle_working_set() {
    // SAFETY: `GetProcessHeap`, `HeapCompact`, `GetCurrentProcess`, and
    // `SetProcessWorkingSetSizeEx` operate on the current process with valid flags;
    // passing `usize::MAX` for both min and max asks the OS to trim idle pages.
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, HEAP_FLAGS(0));
        }
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}
