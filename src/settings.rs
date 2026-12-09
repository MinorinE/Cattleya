use crate::config::{color, Config, DockMode, FpsMode};
use std::{cell::{Cell, RefCell}, mem::size_of, rc::Rc};
use windows::{
    core::{w, Error, Result, HSTRING, PCWSTR},
    Win32::{
        Foundation::{COLORREF, E_FAIL, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{CreateFontW, CreateSolidBrush, DeleteObject, GetSysColorBrush, InvalidateRect,
            CLEARTYPE_QUALITY, COLOR_BTNFACE, DEFAULT_CHARSET, FW_NORMAL, HBRUSH, HFONT},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{Dialogs::{ChooseColorW, CHOOSECOLORW, CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT},
                InitCommonControlsEx, INITCOMMONCONTROLSEX, ICC_BAR_CLASSES, ICC_STANDARD_CLASSES,
                BST_CHECKED, BST_UNCHECKED, TRACKBAR_CLASSW, TBS_HORZ, TBS_AUTOTICKS, TBS_TOOLTIPS,
                TBM_SETRANGEMIN, TBM_SETRANGEMAX, TBM_SETPOS, TBM_SETTICFREQ},
            HiDpi::{GetDpiForWindow, AdjustWindowRectExForDpi},
            Input::KeyboardAndMouse::{GetFocus, SetFocus},
            WindowsAndMessaging::*,
        }
    }
};

const CLASS: PCWSTR = w!("FloatuneSettingsClass");
const TBM_GETPOS_MSG: u32 = WM_USER;
const SAVE: usize = 1;
const CANCEL: usize = 2;
const APPLY: usize = 3;
const DEFAULTS: usize = 4;
const DOCK: usize = 10;
const X: usize = 11;
const Y: usize = 12;
const WIDTH: usize = 13;
const HEIGHT: usize = 14;
const RADIUS: usize = 15;
const SNAP: usize = 16;
const DISTANCE: usize = 17;
const OFFSET_X: usize = 18;
const OFFSET_Y: usize = 19;
const PEEK: usize = 20;
const DURATION: usize = 21;
const ALPHA: usize = 22;
const FAMILY: usize = 23;
const TITLE: usize = 24;
const ARTIST: usize = 25;
const FPS: usize = 26;
const SPECTRUM: usize = 27;
const PROGRESS: usize = 28;
const APP: usize = 29;
const FALLBACK: usize = 30;
const THROUGH: usize = 31;
const COLOR_EDIT: usize = 40;
const SWATCH: usize = 44;
const PICK: usize = 48;
const VALUE: usize = 100;
const MODES: [DockMode; 4] = [DockMode::Floating, DockMode::Island, DockMode::MiniLeft, DockMode::MiniRight];

thread_local! {
    static INSTANCE: Cell<Option<HINSTANCE>> = const { Cell::new(None) };
    static PAGE: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
}
fn page() -> Option<Rc<Page>> { PAGE.with(|s| s.borrow().clone()) }
fn style() -> WINDOW_STYLE {
    WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN
}

struct Child { id: usize, hwnd: HWND, bounds: [i32;4] }
struct Form { hwnd: HWND, instance: HINSTANCE, children: Vec<Child> }
impl Form {
    unsafe fn add(&mut self, id: usize, class: PCWSTR, title: &str, style: WINDOW_STYLE, bounds: [i32;4]) -> Result<HWND> {
        let ex = if matches!(id, X | Y | WIDTH | HEIGHT | OFFSET_X | OFFSET_Y | FAMILY | APP) || (COLOR_EDIT..COLOR_EDIT+4).contains(&id) { WS_EX_CLIENTEDGE } else { WINDOW_EX_STYLE::default() };
        let hwnd = CreateWindowExW(ex, class, &HSTRING::from(title), WS_CHILD | WS_VISIBLE | style,
            0,0,0,0,self.hwnd, HMENU(id as *mut _), self.instance,None)?;
        self.children.push(Child {id, hwnd, bounds});
        Ok(hwnd)
    }
    unsafe fn label(&mut self, title: &str, x:i32,y:i32,width:i32) -> Result<()> {
        self.add(0,w!("STATIC"),title,WINDOW_STYLE(0),[x,y+3,width,21])?;
        Ok(())
    }
    unsafe fn group(&mut self,title:&str,bounds:[i32;4]) -> Result<()> {
        self.add(0,w!("BUTTON"),title,WINDOW_STYLE(BS_GROUPBOX as u32) | WS_GROUP,bounds)?;
        Ok(())
    }
    unsafe fn edit(&mut self,id:usize,title:&str,x:i32,y:i32,label:i32,width:i32) -> Result<()> {
        self.label(title,x,y,label)?;
        let mut style=ES_AUTOHSCROLL;
        if matches!(id,WIDTH|HEIGHT) { style |= ES_NUMBER; }
        self.add(id,w!("EDIT"),"",WS_TABSTOP|WINDOW_STYLE(style as u32),[x+label,y,width,23])?;
        Ok(())
    }
    unsafe fn combo(&mut self,id:usize,title:&str,x:i32,y:i32,choices:[&str;4]) -> Result<()> {
        self.label(title,x,y,80)?;
        let h=self.add(id,w!("COMBOBOX"),"",WS_TABSTOP|WS_VSCROLL|WINDOW_STYLE(CBS_DROPDOWNLIST as u32),[x+80,y,244,160])?;
        for choice in choices {
            let text=HSTRING::from(choice);
            if SendMessageW(h,CB_ADDSTRING,WPARAM(0),LPARAM(text.as_ptr() as isize)).0 < 0 {
                return Err(Error::new(E_FAIL,"Cannot populate combo box"));
            }
        }
        Ok(())
    }
    unsafe fn check(&mut self,id:usize,title:&str,x:i32,y:i32,width:i32) -> Result<()> {
        self.add(id,w!("BUTTON"),title,WS_TABSTOP|WINDOW_STYLE(BS_AUTOCHECKBOX as u32),[x,y,width,22])?;
        Ok(())
    }
    unsafe fn slider(&mut self,id:usize,title:&str,x:i32,y:i32,min:i32,max:i32) -> Result<()> {
        self.label(title,x,y,84)?;
        let h=self.add(id,TRACKBAR_CLASSW,"",WS_TABSTOP|WINDOW_STYLE(TBS_HORZ|TBS_AUTOTICKS|TBS_TOOLTIPS),[x+84,y,192,27])?;
        SendMessageW(h,TBM_SETRANGEMIN,WPARAM(0),LPARAM(min as isize));
        SendMessageW(h,TBM_SETRANGEMAX,WPARAM(0),LPARAM(max as isize));
        SendMessageW(h,TBM_SETTICFREQ,WPARAM(((max-min)/8).max(1) as usize),LPARAM(0));
        self.add(VALUE+id,w!("STATIC"),"",WINDOW_STYLE(0),[x+281,y+3,55,22])?;
        Ok(())
    }
    unsafe fn build(&mut self) -> Result<()> {
        self.group("窗口与停靠",[12,8,362,291])?;
        self.combo(DOCK,"停靠形态",24,30,["自由悬浮","任务栏灵动岛","左侧吸边 Mini","右侧吸边 Mini"])?;
        self.edit(X,"位置 X",24,61,70,87)?;
        self.edit(Y,"位置 Y",197,61,68,87)?;
        self.edit(WIDTH,"画布宽度",24,91,70,87)?;
        self.edit(HEIGHT,"画布高度",197,91,68,87)?;
        self.slider(RADIUS,"圆角",24,122,0,48)?;
        self.edit(OFFSET_X,"岛偏移 X",24,153,70,87)?;
        self.edit(OFFSET_Y,"岛偏移 Y",197,153,68,87)?;
        self.check(SNAP,"启用边缘吸附",24,182,300)?;
        self.slider(DISTANCE,"吸附距离",24,208,0,96)?;
        self.check(PEEK,"切歌时自动展开",24,237,300)?;
        self.slider(DURATION,"展开时长",24,263,0,150)?;

        self.group("播放与交互",[12,307,362,184])?;
        self.combo(FPS,"帧率档位",24,331,["自适应高刷","显示器原生刷新率","锁定 60 FPS","锁定 30 FPS"])?;
        self.edit(APP,"首选播放器",24,365,80,244)?;
        self.check(FALLBACK,"允许回退到其他播放器",24,398,310)?;
        self.check(SPECTRUM,"显示频谱",24,427,150)?;
        self.check(PROGRESS,"显示进度条",197,427,150)?;
        self.check(THROUGH,"鼠标穿透",24,456,300)?;

        self.group("配色",[386,8,362,224])?;
        for (i,title) in ["背景","歌名","歌手","强调色"].iter().enumerate() {
            let y=35+i as i32*37;
            self.label(title,400,y,66)?;
            self.add(SWATCH+i,w!("STATIC"),"",WINDOW_STYLE(0x0100|0x1000),[470,y,33,23])?;
            self.add(COLOR_EDIT+i,w!("EDIT"),"",WS_TABSTOP|WINDOW_STYLE(ES_AUTOHSCROLL as u32),[515,y,117,23])?;
            self.add(PICK+i,w!("BUTTON"),"选色…",WS_TABSTOP|WINDOW_STYLE(BS_PUSHBUTTON as u32),[644,y,87,24])?;
        }
        self.slider(ALPHA,"不透明度",400,191,0,255)?;
        self.group("字体",[386,242,362,140])?;
        self.edit(FAMILY,"字体名称",400,269,84,242)?;
        self.slider(TITLE,"歌名字号",400,305,10,32)?;
        self.slider(ARTIST,"歌手字号",400,340,8,24)?;

        for (id,title,x,width) in [(DEFAULTS,"恢复默认",12,96),(APPLY,"应用",470,84),(SAVE,"保存",566,84),(CANCEL,"取消",662,86)] {
            let style=if id==SAVE {BS_DEFPUSHBUTTON} else {BS_PUSHBUTTON};
            self.add(id,w!("BUTTON"),title,WS_TABSTOP|WINDOW_STYLE(style as u32),[x,501,width,30])?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
struct External { mode: DockMode, x:i32, y:i32, through:bool }
impl From<&Config> for External {
    fn from(c:&Config)->Self { Self { mode:c.dock_mode,x:c.x,y:c.y,through:c.click_through } }
}
struct Page {
    form:Form, main:HWND, font:Cell<HFONT>, brushes:[Cell<HBRUSH>;4],
    custom:Cell<[COLORREF;16]>, external:Cell<External>,
}
fn bgr(rgb:u32)->u32 { ((rgb & 255)<<16) | (rgb & 0xff00) | ((rgb>>16)&255) }
impl Page {
    fn h(&self,id:usize)->HWND {
        self.form.children.iter().find(|c|c.id==id).map(|c|c.hwnd).unwrap_or_default()
    }
    unsafe fn msg(&self,id:usize,msg:u32,w:usize,l:isize)->isize {
        SendMessageW(self.h(id),msg,WPARAM(w),LPARAM(l)).0
    }
    unsafe fn text(&self,id:usize)->String {
        let h=self.h(id);
        let mut buf=vec![0u16;GetWindowTextLengthW(h) as usize+1];
        let n=GetWindowTextW(h,&mut buf);
        String::from_utf16_lossy(&buf[..n as usize]).trim().to_owned()
    }
    unsafe fn set(&self,id:usize,value:impl ToString) {
        crate::warn("settings field",SetWindowTextW(self.h(id),&HSTRING::from(value.to_string())));
    }
    unsafe fn checked(&self,id:usize)->bool { self.msg(id,BM_GETCHECK,0,0) as u32 == BST_CHECKED.0 }
    unsafe fn check(&self,id:usize,on:bool) {
        let state = if on { BST_CHECKED } else { BST_UNCHECKED };
        self.msg(id,BM_SETCHECK,state.0 as usize,0);
    }
    unsafe fn label(&self,id:usize) {
        let pos=self.msg(id,TBM_GETPOS_MSG,0,0);
        if id==DURATION {self.set(VALUE+id,format!("{:.1} 秒",pos as f32/10.0));}
        else {self.set(VALUE+id,pos);}
    }
    unsafe fn values(&self,c:&Config) {
        self.msg(DOCK,CB_SETCURSEL,c.dock_mode as usize,0);
        self.msg(FPS,CB_SETCURSEL,c.fps_mode as usize,0);
        for (id,n) in [(X,c.x),(Y,c.y),(WIDTH,c.width),(HEIGHT,c.height),(OFFSET_X,c.island_offset_x),(OFFSET_Y,c.island_offset_y)] {self.set(id,n);}
        for (id,n) in [(RADIUS,c.corner_radius.round() as i32),(ALPHA,c.bg_alpha.into()),(DISTANCE,c.edge_snap_distance),
            (DURATION,(c.peek_duration_sec*10.0).round() as i32),(TITLE,c.title_size.round() as i32),(ARTIST,c.artist_size.round() as i32)] {
            self.msg(id,TBM_SETPOS,1,n as isize);
            self.label(id);
        }
        for (id,on) in [(SNAP,c.edge_snap_enabled),(PEEK,c.peek_on_track_change),(SPECTRUM,c.spectrum_enabled),
            (PROGRESS,c.progress_enabled),(FALLBACK,c.fallback_any_player),(THROUGH,c.click_through)] {self.check(id,on);}
        for (i,rgb) in [c.bg_color,c.title_color,c.artist_color,c.accent_color].into_iter().enumerate() {
            self.set(COLOR_EDIT+i,format!("#{rgb:06X}"));
        }
        self.set(FAMILY,&c.font_family);
        self.set(APP,c.preferred_app.as_deref().unwrap_or(""));
    }
    unsafe fn read(&self)->std::result::Result<Config,String> {
        let number=|id,label:&str| self.text(id).parse::<i32>().map_err(|_|format!("{label}必须是有效整数。"));
        let width=number(WIDTH,"画布宽度")?;
        let height=number(HEIGHT,"画布高度")?;
        if width<176 || height<96 {return Err("画布宽度至少为 176，高度至少为 96。".into());}
        let scale = GetDpiForWindow(self.main) as f64 / 96.0;
        let pixels = |n| (f64::from(n) * scale).round() as i32;
        if pixels(width).checked_mul(pixels(height)).and_then(|area|area.checked_mul(4)).is_none() {
            return Err("画布尺寸超过当前 DPI 可用的位图范围。".into());
        }
        let font_family=self.text(FAMILY);
        if font_family.is_empty() {return Err("请输入字体名称。".into());}
        let mut colors=[0;4];
        for (i,c) in colors.iter_mut().enumerate() {
            *c=color(&self.text(COLOR_EDIT+i)).ok_or("颜色必须使用 #RRGGBB 格式。")?;
        }
        let pos=|id|self.msg(id,TBM_GETPOS_MSG,0,0);
        let app=self.text(APP);
        Ok(Config {
            x:number(X,"位置 X")?, y:number(Y,"位置 Y")?, width,height,
            dock_mode:*MODES.get(self.msg(DOCK,CB_GETCURSEL,0,0) as usize).ok_or("请选择停靠形态。")?,
            fps_mode:*FpsMode::ALL.get(self.msg(FPS,CB_GETCURSEL,0,0) as usize).ok_or("请选择帧率档位。")?,
            corner_radius:pos(RADIUS) as f32, edge_snap_distance:pos(DISTANCE) as i32,
            island_offset_x:number(OFFSET_X,"岛偏移 X")?,island_offset_y:number(OFFSET_Y,"岛偏移 Y")?,
            peek_duration_sec:pos(DURATION) as f32/10.0, peek_on_track_change:self.checked(PEEK),
            edge_snap_enabled:self.checked(SNAP), bg_alpha:pos(ALPHA) as u8,
            bg_color:colors[0],title_color:colors[1],artist_color:colors[2],accent_color:colors[3],
            font_family,title_size:pos(TITLE) as f32,artist_size:pos(ARTIST) as f32,
            spectrum_enabled:self.checked(SPECTRUM),progress_enabled:self.checked(PROGRESS),
            preferred_app:(!app.is_empty()).then_some(app),fallback_any_player:self.checked(FALLBACK),
            click_through:self.checked(THROUGH),
        })
    }

    unsafe fn preview(&self,i:usize) {
        if let Some(rgb)=color(&self.text(COLOR_EDIT+i)) {
            let brush=CreateSolidBrush(COLORREF(bgr(rgb)));
            if !brush.is_invalid() {
                let old=self.brushes[i].replace(brush);
                if !old.is_invalid() {let _=DeleteObject(old);}
                let _=InvalidateRect(self.h(SWATCH+i),None,true);
            }
        }
    }
    unsafe fn choose(&self,i:usize) {
        let mut colors=self.custom.get();
        let mut dialog=CHOOSECOLORW { lStructSize:size_of::<CHOOSECOLORW>() as u32,
            hwndOwner:self.form.hwnd,hInstance:HWND::default(),
            rgbResult:COLORREF(bgr(color(&self.text(COLOR_EDIT+i)).unwrap_or(0))),
            lpCustColors:colors.as_mut_ptr(),Flags:CC_RGBINIT|CC_FULLOPEN|CC_ANYCOLOR,..Default::default() };
        let ok=crate::modal(self.main,||ChooseColorW(&mut dialog)).as_bool();
        self.custom.set(colors);
        if ok && IsWindow(self.form.hwnd).as_bool() {
            self.set(COLOR_EDIT+i,format!("#{:06X}",bgr(dialog.rgbResult.0)));
        }
    }
    unsafe fn apply(&self)->bool {
        match self.read().and_then(|c|c.save().map_err(|err|format!("无法保存 config.ini：{err}"))) {
            Ok(())=>{
                if SendMessageW(self.main,crate::WM_APP_RELOAD_CONFIG,WPARAM(0),LPARAM(0)).0 == 0 {
                    crate::modal(self.main,||MessageBoxW(self.form.hwnd,w!("配置已保存，主卡重载失败。详情见 debug.log。"),w!("Floatune 设置"),MB_OK|MB_ICONWARNING));
                    return false;
                }
                crate::log(format_args!("Settings applied"));
                true
            }
            Err(reason)=>{
                crate::modal(self.main,||MessageBoxW(self.form.hwnd,&HSTRING::from(reason),w!("Floatune 设置"),MB_OK|MB_ICONWARNING));
                false
            }
        }
    }
    unsafe fn layout(&self,dpi:u32,origin:Option<(i32,i32)>)->Result<()> {
        let px=|v:i32|((v as i64*dpi as i64+48)/96) as i32;
        let mut rect=RECT { right:px(760),bottom:px(540),..Default::default() };
        AdjustWindowRectExForDpi(&mut rect,style(),false,WINDOW_EX_STYLE::default(),dpi)?;
        let (x,y)=origin.unwrap_or_default();
        let mut flags=SWP_NOZORDER|SWP_NOACTIVATE;
        if origin.is_none() {flags|=SWP_NOMOVE;}
        SetWindowPos(self.form.hwnd,None,x,y,rect.right-rect.left,rect.bottom-rect.top,flags)?;
        let font=CreateFontW(-px(14),0,0,0,FW_NORMAL.0 as i32,0,0,0,DEFAULT_CHARSET.0 as u32,
            0,0,CLEARTYPE_QUALITY.0 as u32,0,w!("Microsoft YaHei UI"));
        if font.is_invalid() {return Err(Error::from_win32());}
        let old=self.font.replace(font);
        for child in &self.form.children {
            SendMessageW(child.hwnd,WM_SETFONT,WPARAM(font.0 as usize),LPARAM(1));
        }
        if !old.is_invalid() {let _=DeleteObject(old);}
        for child in &self.form.children {
            let [x,y,w,h]=child.bounds;
            SetWindowPos(child.hwnd,None,px(x),px(y),px(w),px(h),SWP_NOZORDER|SWP_NOACTIVATE)?;
        }
        Ok(())
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        unsafe {
            let font=self.font.get();
            if !font.is_invalid() {let _=DeleteObject(font);}
            for slot in &self.brushes {
                let brush=slot.get();
                if !brush.is_invalid() {let _=DeleteObject(brush);}
            }
        }
    }
}

pub(super) unsafe fn sync_external() {
    let Some(page)=page() else {return};
    let next=crate::CONFIG.with(|c| External::from(&*c.borrow()));
    let old=page.external.replace(next);
    if next.mode!=old.mode {page.msg(DOCK,CB_SETCURSEL,next.mode as usize,0);}
    if next.x!=old.x {page.set(X,next.x);}
    if next.y!=old.y {page.set(Y,next.y);}
    if next.through!=old.through {page.check(THROUGH,next.through);}
}

pub(super) unsafe fn open(main:HWND)->Result<()> {
    if let Some(page)=page() {
        let _=ShowWindow(page.form.hwnd,SW_RESTORE);
        let _=SetForegroundWindow(page.form.hwnd);
        return Ok(());
    }
    let instance=HINSTANCE::from(GetModuleHandleW(None)?);
    if INSTANCE.get().is_none() {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {dwSize:size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC:ICC_BAR_CLASSES|ICC_STANDARD_CLASSES}).ok()?;
        let class=WNDCLASSW {lpfnWndProc:Some(proc),hInstance:instance,lpszClassName:CLASS,
            hCursor:LoadCursorW(None,IDC_ARROW)?,hbrBackground:GetSysColorBrush(COLOR_BTNFACE),..Default::default()};
        if RegisterClassW(&class)==0 {return Err(Error::from_win32());}
        INSTANCE.set(Some(instance));
    }
    let hwnd=CreateWindowExW(WINDOW_EX_STYLE::default(),CLASS,w!("Floatune 设置"),style(),
        CW_USEDEFAULT,CW_USEDEFAULT,760,540,None,None,instance,None)?;
    let result=(||->Result<()> {
        let mut form=Form {hwnd,instance,children:Vec::new()};
        form.build()?;
        let config=crate::CONFIG.with(|s|s.borrow().clone());
        let p=Rc::new(Page {form,main,font:Cell::default(),brushes:Default::default(),
            custom:Cell::new([COLORREF(0xffffff);16]),external:Cell::new(External::from(&config))});
        PAGE.with(|s|*s.borrow_mut()=Some(p.clone()));
        p.layout(GetDpiForWindow(hwnd),None)?;
        p.values(&config);
        let _=ShowWindow(hwnd,SW_SHOW);
        let _=SetForegroundWindow(hwnd);
        let _=SetFocus(p.h(DOCK));
        crate::log(format_args!("Settings opened"));
        Ok(())
    })();
    if result.is_err() {crate::warn("destroy incomplete settings",DestroyWindow(hwnd));}
    result
}

pub(super) unsafe fn is_dialog_message(msg:&MSG)->bool {
    page().is_some_and(|p| (msg.hwnd==p.form.hwnd || IsChild(p.form.hwnd,msg.hwnd).as_bool())
        && IsDialogMessageW(p.form.hwnd,msg).as_bool())
}

pub(super) unsafe fn shutdown() {
    if let Some(p)=page() {crate::warn("close settings",DestroyWindow(p.form.hwnd));}
    if let Some(instance)=INSTANCE.take() {crate::warn("unregister settings",UnregisterClassW(CLASS,instance));}
}

unsafe extern "system" fn proc(hwnd:HWND,message:u32,w:WPARAM,l:LPARAM)->LRESULT {
    let Some(p)=page().filter(|p|p.form.hwnd==hwnd) else {return DefWindowProcW(hwnd,message,w,l)};
    match message {
        WM_COMMAND=>{
            let id=w.0 & 0xffff;
            let event=(w.0>>16) as u32;
            if (COLOR_EDIT..COLOR_EDIT+4).contains(&id) && event==EN_CHANGE {
                p.preview(id-COLOR_EDIT);
            } else if event==0 {
                match id {
                    DEFAULTS=>p.values(&Config::default()),
                    APPLY=>{p.apply();}
                    SAVE=>{if p.apply(){crate::warn("close settings",DestroyWindow(hwnd));}}
                    CANCEL=>crate::warn("cancel settings",DestroyWindow(hwnd)),
                    _ if (PICK..PICK+4).contains(&id)=>p.choose(id-PICK),
                    _ if (SWATCH..SWATCH+4).contains(&id)=>p.choose(id-SWATCH),
                    _=>()
                }
            }
        }
        WM_HSCROLL=>{
            if let Some(c)=p.form.children.iter().find(|c|c.hwnd.0 as isize==l.0) {p.label(c.id);}
        }
        WM_CTLCOLORSTATIC=>{
            for i in 0..4 {
                if p.h(SWATCH+i).0 as isize==l.0 && !p.brushes[i].get().is_invalid() {
                    return LRESULT(p.brushes[i].get().0 as isize);
                }
            }
            return DefWindowProcW(hwnd,message,w,l);
        }
        WM_DPICHANGED=>{
            if let Some(rect)=(l.0 as *const RECT).as_ref() {
                crate::warn("settings DPI layout",p.layout((w.0 & 0xffff) as u32,Some((rect.left,rect.top))));
            }
        }
        // IsDialogMessage sends DM_GETDEFID to locate the default pushbutton.
        WM_USER=>return LRESULT((0x534b << 16) | SAVE as isize),
        WM_NEXTDLGCTL=>{
            let next = if l.0 != 0 { Some(HWND(w.0 as *mut _)) }
                else { GetNextDlgTabItem(hwnd,GetFocus(),w.0 != 0).ok() };
            if let Some(control) = next { let _ = SetFocus(control); }
        }
        WM_NCDESTROY=>{
            PAGE.with(|s|s.borrow_mut().take());
            crate::log(format_args!("Settings closed"));
            return DefWindowProcW(hwnd,message,w,l);
        }
        _=>return DefWindowProcW(hwnd,message,w,l),
    }
    LRESULT(0)
}
