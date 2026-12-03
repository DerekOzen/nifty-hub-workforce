//! Reads the browser address bar with UI Automation and reduces it to the registrable domain
//! immediately. The raw value never leaves this function.
//!
//! Only the address bar itself is ever matched (Chromium's `OmniboxViewViews` control, or
//! Firefox's `urlbar-input`), so text fields inside web pages are never read. While the address
//! bar has keyboard focus (the employee is typing in it) it is not read at all.

use agent_core::domain::{self, DomainInfo};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement, IUIAutomationValuePattern, TreeScope_Descendants,
    UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId, UIA_ValuePatternId,
};

pub struct Uia {
    automation: IUIAutomation,
    chromium: IUIAutomationCondition,
    firefox: IUIAutomationCondition,
    cache: Option<(isize, IUIAutomationElement)>,
}

impl Uia {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let chromium = automation.CreatePropertyCondition(UIA_ClassNamePropertyId, &VARIANT::from("OmniboxViewViews"))?;
            let firefox = automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from("urlbar-input"))?;
            Ok(Self { automation, chromium, firefox, cache: None })
        }
    }

    /// `Ok(Some(domain))`, `Ok(None)` when the address isn't a recognisable site, or `Err(())`
    /// when the current site can't be confirmed (address bar focused or unreadable).
    pub fn address(&mut self, hwnd: HWND, firefox: bool) -> Result<Option<DomainInfo>, ()> {
        let key = hwnd.0 as isize;
        let el = match &self.cache {
            Some((k, e)) if *k == key => e.clone(),
            _ => {
                let found = unsafe {
                    let root = self.automation.ElementFromHandle(hwnd).map_err(|_| ())?;
                    let cond = if firefox { &self.firefox } else { &self.chromium };
                    // No address bar at all (an installed web app window, for example).
                    match root.FindFirst(TreeScope_Descendants, cond) {
                        Ok(e) => e,
                        Err(_) => return Ok(None),
                    }
                };
                self.cache = Some((key, found.clone()));
                found
            }
        };
        let focused = unsafe { el.CurrentHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(true) };
        if focused {
            // The employee is typing in the address bar: what it shows is not the open site.
            return Err(());
        }
        let value = unsafe {
            el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).and_then(|p| p.CurrentValue())
        };
        match value {
            Ok(bstr) => {
                let info = domain::parse_address(&bstr.to_string());
                drop(bstr);
                Ok(info)
            }
            Err(_) => {
                self.cache = None;
                Err(())
            }
        }
    }
}
