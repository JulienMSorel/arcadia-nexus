//! Capture of the main screen with DXGI Desktop Duplication, across
//! changes of desktop.

use std::time::{Duration, Instant};

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

use super::code;
use super::desktop::Follower;
use crate::picture::Picture;

/// The main screen and the graphics card it is connected to.
pub struct Screen {
    pub card: String,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    pub area: RECT,
}

impl Screen {
    pub fn main() -> Result<Screen> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut adapters = 0..;
            while let Ok(adapter) = factory.EnumAdapters1(adapters.next().unwrap_or(0)) {
                let mut outputs = 0..;
                while let Ok(output) = adapter.EnumOutputs(outputs.next().unwrap_or(0)) {
                    let area = output.GetDesc()?.DesktopCoordinates;
                    // The main screen is the one that starts at 0,0.
                    if (area.left, area.top) == (0, 0) && area.right > 0 {
                        return Screen::on(&adapter, output.cast()?, area);
                    }
                }
            }
        }
        Err(E_FAIL.into())
    }

    unsafe fn on(adapter: &IDXGIAdapter1, output: IDXGIOutput1, area: RECT) -> Result<Screen> {
        let name = adapter.GetDesc1()?.Description;
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let create = |flags: D3D11_CREATE_DEVICE_FLAG| {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            device.zip(context).ok_or(E_FAIL.into())
        };
        let (device, context): (ID3D11Device, ID3D11DeviceContext) =
            create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
                .or_else(|_: windows::core::Error| create(D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
        // The video encoders use the device from their own threads.
        let _ = device
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        Ok(Screen {
            card: String::from_utf16_lossy(&name[..end]).trim().to_string(),
            device,
            context,
            output,
            area,
        })
    }

    /// A point of the screen in pixels, from fractions of its size.
    pub fn point(&self, x: f64, y: f64) -> (i32, i32) {
        (
            self.area.left + ((self.area.right - self.area.left) as f64 * x) as i32,
            self.area.top + ((self.area.bottom - self.area.top) as f64 * y) as i32,
        )
    }

    pub fn texture(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        staging: bool,
    ) -> Result<ID3D11Texture2D> {
        let description = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            BindFlags: if staging {
                0
            } else {
                D3D11_BIND_RENDER_TARGET.0 as u32
            },
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe {
            self.device
                .CreateTexture2D(&description, None, Some(&mut texture))?
        };
        texture.ok_or(E_FAIL.into())
    }

    /// Reads a staging texture; the function gets the bytes and the bytes
    /// per row.
    pub fn read<T>(
        &self,
        texture: &ID3D11Texture2D,
        rows: usize,
        with: impl FnOnce(&[u8], usize) -> T,
    ) -> Result<T> {
        unsafe {
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let pitch = map.RowPitch as usize;
            let bytes = std::slice::from_raw_parts(map.pData.cast::<u8>(), pitch * rows);
            let result = with(bytes, pitch);
            self.context.Unmap(texture, 0);
            Ok(result)
        }
    }
}

pub enum Grab {
    /// A new picture.
    Picture,
    /// Nothing changed on the screen.
    Nothing,
    /// The capture ended (or could not start); the next grab tries again.
    Lost,
}

/// How waiting for a change went.
#[derive(Debug, PartialEq, Eq)]
pub enum Arrived {
    /// It came, and there is a real picture.
    Picture,
    /// It came, but there was no real picture. Why.
    NoPicture(String),
    /// It did not come in time (or the test was stopped).
    Never,
}

/// Both textures have the size of the screen.
struct Pictures {
    /// The last picture, on the graphics card.
    latest: ID3D11Texture2D,
    /// The same, readable.
    readable: ID3D11Texture2D,
    width: u32,
    height: u32,
}

pub struct Capture<'a> {
    screen: &'a Screen,
    pub desktop: Follower,
    duplication: Option<IDXGIOutputDuplication>,
    /// The next picture is the first of this duplication: always whole.
    first: bool,
    pictures: Option<Pictures>,
    last_error: Option<String>,
    /// Since when there is no picture.
    gone: Option<Instant>,
    /// Every time the capture came back: the desktop, and the milliseconds
    /// from losing it to the first real picture.
    pub recovered: Vec<(String, u128)>,
}

impl<'a> Capture<'a> {
    pub fn new(screen: &'a Screen) -> Capture<'a> {
        Capture {
            screen,
            desktop: Follower::default(),
            duplication: None,
            first: false,
            pictures: None,
            last_error: None,
            gone: None,
            recovered: vec![],
        }
    }

    fn duplicate(&mut self) -> Result<()> {
        unsafe {
            let duplication = self.screen.output.DuplicateOutput(&self.screen.device)?;
            let mode = duplication.GetDesc().ModeDesc;
            let same = self
                .pictures
                .as_ref()
                .is_some_and(|p| (p.width, p.height) == (mode.Width, mode.Height));
            if !same {
                let new = |staging| {
                    let format = DXGI_FORMAT_B8G8R8A8_UNORM;
                    self.screen
                        .texture(mode.Width, mode.Height, format, staging)
                };
                self.pictures = Some(Pictures {
                    latest: new(false)?,
                    readable: new(true)?,
                    width: mode.Width,
                    height: mode.Height,
                });
            }
            self.duplication = Some(duplication);
            self.first = true;
        }
        Ok(())
    }

    /// Waits up to `wait` ms for something to change on the screen.
    pub fn grab(&mut self, wait: u32) -> Grab {
        if self.duplication.is_none() {
            if let Err(e) = self.duplicate() {
                self.last_error = Some(code(&e));
                std::thread::sleep(Duration::from_millis(5));
                return Grab::Lost;
            }
        }
        match self.next(wait) {
            Ok(true) => Grab::Picture,
            Ok(false) => Grab::Nothing,
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Grab::Nothing,
            Err(e) => {
                self.last_error = Some(code(&e));
                self.duplication = None;
                Grab::Lost
            }
        }
    }

    fn next(&mut self, wait: u32) -> Result<bool> {
        let (Some(duplication), Some(pictures)) = (&self.duplication, &self.pictures) else {
            return Err(E_FAIL.into());
        };
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            duplication.AcquireNextFrame(wait, &mut info, &mut resource)?;
            // Without a present time only the mouse moved.
            let new = self.first || info.LastPresentTime != 0;
            if let (true, Some(resource)) = (new, resource) {
                let texture: ID3D11Texture2D = resource.cast()?;
                self.screen.context.CopyResource(&pictures.latest, &texture);
            }
            duplication.ReleaseFrame()?;
            self.first = false;
            Ok(new)
        }
    }

    /// The last picture on the graphics card, with its size.
    pub fn latest(&self) -> Option<(&ID3D11Texture2D, u32, u32)> {
        self.pictures
            .as_ref()
            .map(|p| (&p.latest, p.width, p.height))
    }

    /// Copies the last picture to memory and gives its bytes.
    pub fn read<T>(&self, with: impl FnOnce(&[u8], usize) -> T) -> Result<T> {
        let pictures = self
            .pictures
            .as_ref()
            .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        unsafe {
            self.screen
                .context
                .CopyResource(&pictures.readable, &pictures.latest)
        };
        self.screen
            .read(&pictures.readable, pictures.height as usize, with)
    }

    /// The last picture, shrunk to at most `max_width`.
    fn picture(&self, max_width: usize) -> Result<Picture> {
        let (width, height) = self
            .pictures
            .as_ref()
            .map_or((0, 0), |p| (p.width as usize, p.height as usize));
        self.read(|bytes, pitch| Picture::from_bgra(bytes, width, height, pitch, max_width))
    }

    /// The picture on the screen now, or why there is none. Never an older
    /// one from before the capture was lost.
    pub fn now(&self, max_width: usize) -> std::result::Result<Picture, String> {
        if self.gone.is_some() {
            return Err(self.why());
        }
        self.picture(max_width).map_err(|e| code(&e))
    }

    pub fn is_gone(&self) -> bool {
        self.gone.is_some()
    }

    fn real_picture_now(&self) -> bool {
        self.picture(320).is_ok_and(|p| p.is_real())
    }

    /// Follows the desktop that has the keyboard and takes the next picture
    /// there, keeping count of the interruptions.
    fn tick(&mut self, wait: u32) -> Result<()> {
        let followed = self.desktop.follow();
        if let Ok(true) = followed {
            self.duplication = None;
            self.last_error = None;
            self.gone.get_or_insert(Instant::now());
        }
        match self.grab(wait) {
            Grab::Lost => {
                self.gone.get_or_insert(Instant::now());
            }
            Grab::Picture if self.gone.is_some() && self.real_picture_now() => {
                if let Some(gone) = self.gone.take() {
                    let desktop = self.desktop.name().unwrap_or("?").to_string();
                    self.recovered.push((desktop, gone.elapsed().as_millis()));
                }
            }
            _ => {}
        }
        followed.map(|_| ())
    }

    /// Why there is no picture.
    fn why(&self) -> String {
        self.last_error.clone().unwrap_or("black".into())
    }

    /// The first real picture on the desktop that has the keyboard now.
    /// The error is why there was none.
    pub fn first_picture(&mut self, limit: Duration) -> std::result::Result<(), String> {
        let until = Instant::now() + limit;
        self.gone.get_or_insert(Instant::now());
        while Instant::now() < until {
            self.tick(50).map_err(|e| code(&e))?;
            if self.gone.is_none() {
                self.recovered.clear();
                return Ok(());
            }
        }
        Err(self.why())
    }

    /// Keeps the picture up to date for a while. `false` as soon as
    /// `still` says no.
    pub fn watch(&mut self, time: Duration, still: &dyn Fn() -> bool) -> bool {
        let until = Instant::now() + time;
        while Instant::now() < until {
            if !still() {
                return false;
            }
            let _ = self.tick(20);
        }
        still()
    }

    /// Waits until `wanted` (which is told whether the secure desktop has
    /// the keyboard) says yes and there is a real picture.
    pub fn wait_for(
        &mut self,
        wanted: &dyn Fn(bool) -> bool,
        limit: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Arrived {
        let until = Instant::now() + limit;
        let mut there: Option<Instant> = None;
        loop {
            // Failing to follow is normal for an instant while Windows
            // switches; staying that way is an answer.
            let followed = self.tick(15).map_err(|e| code(&e));
            let secure = super::desktop::input_is_secure();
            if wanted(secure.unwrap_or(true)) {
                // Windows may have switched right after the picture.
                let same = self.desktop.name().map(|n| n != "Default") == secure;
                if followed.is_ok() && same && self.gone.is_none() {
                    return Arrived::Picture;
                }
                if there.get_or_insert(Instant::now()).elapsed() > Duration::from_secs(8) {
                    return Arrived::NoPicture(followed.err().unwrap_or(self.why()));
                }
            } else if Instant::now() > until || stopped() {
                return Arrived::Never;
            }
        }
    }
}
