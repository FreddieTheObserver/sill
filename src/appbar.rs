use std::mem::size_of;
use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::Shell::*,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Edge {
    Top,
    Bottom,
}

pub struct AppBar {
    hwnd: HWND,
    edge: Edge,
    registered: bool,
    // Whether we ever asked to be registered. Removal is sent on exit whenever
    // this is set: if the shell lost track of us, it is a harmless no-op.
    requested: bool,
}

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        ..Default::default()
    }
}

impl AppBar {
    pub fn new(hwnd: HWND, edge: Edge) -> Self {
        Self {
            hwnd,
            edge,
            registered: false,
            requested: false,
        }
    }

    // Fails if the shell already has us, so call it only when the shell is
    // new: at start and after Explorer restarts.
    pub fn register(&mut self, callback_message: u32) {
        let mut d = data(self.hwnd);
        d.uCallbackMessage = callback_message;
        self.requested = true;
        self.registered = unsafe { SHAppBarMessage(ABM_NEW, &mut d) } != 0;
    }

    // Explorer forgets every appbar when it restarts.
    pub fn mark_unregistered(&mut self) {
        self.registered = false;
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    // Reserves a strip of `thickness` pixels on our edge and returns where the
    // shell actually put it, which can differ if another appbar is docked there.
    pub fn reserve(&self, monitor: RECT, thickness: i32) -> RECT {
        let mut d = data(self.hwnd);
        d.uEdge = match self.edge {
            Edge::Top => ABE_TOP,
            Edge::Bottom => ABE_BOTTOM,
        };
        d.rc = monitor;
        match self.edge {
            Edge::Top => d.rc.bottom = d.rc.top + thickness,
            Edge::Bottom => d.rc.top = d.rc.bottom - thickness,
        }
        if !self.registered {
            return d.rc;
        }
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut d);
            match self.edge {
                Edge::Top => d.rc.bottom = d.rc.top + thickness,
                Edge::Bottom => d.rc.top = d.rc.bottom - thickness,
            }
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
        d.rc
    }

    pub fn remove(&mut self) {
        if self.requested {
            unsafe { SHAppBarMessage(ABM_REMOVE, &mut data(self.hwnd)) };
            self.registered = false;
            self.requested = false;
        }
    }
}

pub fn notify_activate(hwnd: HWND) {
    unsafe { SHAppBarMessage(ABM_ACTIVATE, &mut data(hwnd)) };
}

pub fn notify_pos_changed(hwnd: HWND) {
    unsafe { SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut data(hwnd)) };
}
