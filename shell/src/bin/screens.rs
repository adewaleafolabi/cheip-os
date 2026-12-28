//! Renderizza le schermate della shell in PNG 720x1280 (risoluzione del Lumia 735)
//! con il renderer software, senza display. Uso: cheip-screens <cartella>

use cheip_shell::controller;
use cheip_shell::*;
use chrono::NaiveDate;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::ComponentHandle;
use slint::Model;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

// CHEIP_W / CHEIP_H: another screen size (pixels at scale 2)
fn w_px() -> u32 { std::env::var("CHEIP_W").ok().and_then(|v| v.parse().ok()).unwrap_or(720) }
fn h_px() -> u32 { std::env::var("CHEIP_H").ok().and_then(|v| v.parse().ok()).unwrap_or(1280) }

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

struct Ctx {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    out: String,
    frames: Vec<image::RgbImage>,
}

impl Ctx {
    fn advance(&self, ms: u64) {
        let steps = (ms / 16).max(1);
        for n in 0..steps {
            self.clock.set(self.clock.get() + Duration::from_millis(ms / steps));
            slint::platform::update_timers_and_animations();
            // a page that has just been asked for is made when it is drawn,
            // as on the phone: without this it only existed at the picture
            if n < 2 {
                self.window.request_redraw();
                let mut buf = vec![PremultipliedRgbaColor::default(); (w_px() * h_px()) as usize];
                self.window.draw_if_needed(|r| { r.render(&mut buf, w_px() as usize); });
            }
        }
    }

    fn shot(&mut self, name: &str) {
        self.window.request_redraw();
        let mut buf = vec![PremultipliedRgbaColor::default(); (w_px() * h_px()) as usize];
        self.window.draw_if_needed(|r| {
            r.render(&mut buf, w_px() as usize);
        });
        let mut img = image::RgbImage::new(w_px(), h_px());
        for (i, p) in buf.iter().enumerate() {
            img.put_pixel(i as u32 % w_px(), i as u32 / w_px(), image::Rgb([p.red, p.green, p.blue]));
        }
        let path = format!("{}/{:02}-{name}.png", self.out, self.frames.len() + 1);
        img.save(&path).expect("salvataggio PNG");
        println!("{path}");
        self.frames.push(img);
    }
}

fn sh(cmd: &str, args: &[&str]) -> bool {
    std::process::Command::new(cmd).args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// Home finta con media veri: immagini, video, musica con tag, PDF, DOCX
fn demo_home(home: &std::path::Path) {
    use std::io::Write;
    let _ = std::fs::remove_dir_all(home);
    for d in ["Documents", "Downloads", "Pictures", "Movies", "Music"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    // Immagini astratte generate: niente foto vere
    let palette = [(198, 255, 61), (255, 122, 26), (61, 169, 255), (255, 79, 163), (177, 140, 255), (40, 40, 40), (255, 210, 60), (60, 220, 170), (230, 230, 230)];
    for (i, (r, g, b)) in palette.iter().enumerate() {
        let img = image::RgbImage::from_fn(600, 600, |x, y| {
            let t = ((x as f32 / 600.0) + (y as f32 / 600.0)) / 2.0;
            let ring = (((x as f32 - 300.0).powi(2) + (y as f32 - 300.0).powi(2)).sqrt() / (40.0 + i as f32 * 8.0)) as u32 % 2;
            let k = if ring == 0 { 1.0 } else { 0.55 };
            image::Rgb([(*r as f32 * k * (1.0 - t * 0.5)) as u8, (*g as f32 * k * (1.0 - t * 0.5)) as u8, (*b as f32 * k * (1.0 - t * 0.5)) as u8])
        });
        img.save(home.join(format!("Pictures/IMG_2026112{}_{:02}.jpg", i % 5, i))).unwrap();
    }
    let movies = home.join("Movies");
    for (name, src, d) in [("Sunset test.mp4", "mandelbrot=size=640x360:rate=15", "4"), ("Bars.mp4", "smptehdbars=size=640x360:rate=15", "75"), ("Life.mp4", "life=size=640x360:rate=15:mold=10:ratio=0.2", "12"), ("Pattern.mp4", "testsrc2=size=640x360:rate=15", "203")] {
        let out = movies.join(name);
        sh("ffmpeg", &["-y", "-f", "lavfi", "-i", src, "-t", d, "-c:v", "mpeg4", "-q:v", "8", out.to_str().unwrap()]);
    }
    let cover = home.join("cover.png");
    image::RgbImage::from_fn(400, 400, |x, y| {
        let v = ((x / 50 + y / 50) % 2) as u8;
        if v == 0 { image::Rgb([198, 255, 61]) } else { image::Rgb([20, 20, 20]) }
    })
    .save(&cover)
    .unwrap();
    let music = home.join("Music");
    for (i, (title, artist, secs)) in [("Night Drive", "Second Dream", "214"), ("Lake Maggiore", "Second Dream", "187"), ("Overtake", "Cheip", "163"), ("Garage Loop", "Cheip", "241")].iter().enumerate() {
        let out = music.join(format!("{:02} {title}.flac", i + 1));
        let mut args = vec!["-y", "-f", "lavfi", "-i", "anullsrc=r=22050:cl=mono"];
        if i < 2 {
            args.extend(["-i", cover.to_str().unwrap(), "-map", "0:a", "-map", "1:v", "-disposition:v", "attached_pic"]);
        }
        let t = format!("title={title}");
        let a = format!("artist={artist}");
        args.extend(["-t", secs, "-metadata", &t, "-metadata", &a, out.to_str().unwrap()]);
        sh("ffmpeg", &args);
    }
    let _ = std::fs::remove_file(&cover);
    // PDF con testo, creato con MuPDF
    let page = home.join("page.txt");
    std::fs::write(&page, "%%MediaBox 0 0 360 500\n%%Font F1 Helvetica\nBT /F1 26 Tf 30 430 Td (Cheip OS) Tj ET\nBT /F1 13 Tf 30 400 Td (Installation guide for MSM8x26 Lumias) Tj ET\nBT /F1 11 Tf 30 360 Td (1. Back up the eMMC in mass storage mode) Tj ET\nBT /F1 11 Tf 30 340 Td (2. Boot menu, BootShim, lk2nd) Tj ET\nBT /F1 11 Tf 30 320 Td (3. Write the Cheip OS image) Tj ET\n").unwrap();
    sh("mutool", &["create", "-o", home.join("Documents/Cheip OS install guide.pdf").to_str().unwrap(), page.to_str().unwrap(), page.to_str().unwrap()]);
    sh("mutool", &["create", "-o", home.join("Downloads/lk2nd-notes.pdf").to_str().unwrap(), page.to_str().unwrap()]);
    let _ = std::fs::remove_file(&page);
    let docx = home.join("Documents/Client brief.docx");
    let mut z = zip::ZipWriter::new(std::fs::File::create(&docx).unwrap());
    z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
    z.write_all(b"<w:document><w:body><w:p><w:r><w:t>Client brief</w:t></w:r></w:p><w:p><w:r><w:t>Build a launcher with round minimal icons, ChromeOS style.</w:t></w:r></w:p><w:p><w:r><w:t>Files app with gallery, video and music player.</w:t></w:r></w:p></w:body></w:document>").unwrap();
    z.finish().unwrap();
    std::fs::write(home.join("Documents/groceries.txt"), "Milk\nBread\nCat food\n").unwrap();
    std::fs::write(home.join("Downloads/firmware.zip"), vec![0u8; 3_400_000]).unwrap();
    std::fs::write(home.join("Downloads/Speed Launcher.apk"), cheip_shell::apk::demo_apk("org.cheipstudio.speedlauncher", "2.4.0", 24, 26)).unwrap();
}

/// Checks that failed: the program ends with an error then, after the last
/// picture
static WRONG: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One line that says if something did what it should
fn check(what: &str, ok: bool) {
    println!("CHECK {} {what}", if ok { "ok    " } else { "FAILED" });
    if !ok {
        WRONG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Settings > Accounts: an account's page, the question before it goes, and
/// the sheet that adds one, typed in as a user would
fn account_shots(ctx: &mut Ctx, ui: &AppWindow) {
    let window = ctx.window.clone();
    let write = |t: &str| {
        for c in t.chars() {
            let text: slint::SharedString = c.into();
            window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text });
        }
    };
    let set = ui.global::<Settings>();
    let mut snap = |name: &str, ms: u64| {
        ctx.advance(ms);
        ctx.shot(name);
    };
    set.invoke_row_clicked("nav:account:a2".into());
    snap("settings-account-failed", 500);
    set.invoke_back();
    set.invoke_row_clicked("nav:account:a1".into());
    snap("settings-account", 500);
    set.invoke_row_clicked("act:accpass:a1".into());
    snap("settings-account-password", 600);
    set.set_acc_error("Wrong username or password".into());
    snap("settings-account-password-wrong", 400);
    set.invoke_acc_close();
    set.invoke_row_clicked("act:accask:a1".into());
    snap("settings-account-remove", 400);
    set.invoke_acc_close();
    set.invoke_back();
    set.invoke_row_clicked("act:accadd".into());
    snap("settings-add-account", 600);
    // enter goes to the next field; nothing typed in the server
    write("ada");
    write("\n");
    snap("settings-add-account-server", 500);
    // the error of an answer that comes while the server is written in
    set.set_acc_error("Wrong username or password".into());
    snap("settings-add-account-server-error", 500);
    write("c");
    snap("settings-add-account-server-again", 500);
    write("\u{8}");
    set.set_acc_error("".into());
    write("\n");
    snap("settings-add-account-password", 500);
    write("secret");
    write("\n");
    snap("settings-add-account-no-server", 500);
    set.set_acc_error("".into());
    set.set_acc_checking(true);
    snap("settings-add-account-checking", 300);
    set.invoke_acc_close();
    snap("settings-accounts-again", 300);
    set.invoke_row_clicked("act:accadd".into());
    snap("settings-add-account-empty", 300);
    write("ada@icloud.com\n");
    snap("settings-add-account-icloud", 600);
    set.invoke_acc_close();
    ui.global::<Style>().invoke_set_theme(1);
    snap("settings-accounts-light", 500);
    set.invoke_row_clicked("act:accadd".into());
    snap("settings-add-account-light", 600);
    set.invoke_acc_close();
    ui.global::<Style>().invoke_set_theme(0);
    set.set_query("caldav".into());
    set.invoke_search("caldav".into());
    set.invoke_open_page("".into());
    snap("settings-accounts-search", 800);
    set.set_query("".into());
    // an account waiting for its turn to sync
    cheip_shell::ctl_caldav::hold("a1", &cheip_shell::ctl_caldav::PARTS);
    controller::open_settings_page(ui, "accounts");
    set.invoke_row_clicked("nav:account:a1".into());
    snap("settings-account-syncing", 800);
}

/// Settings > Accounts with calendars and contacts: what adding one gives,
/// the switches of its page and the questions before one goes off. Taps as a
/// finger would; the server's answers are played here
fn account_part_shots(ctx: &mut Ctx, ui: &AppWindow, st: &controller::Shared) {
    use cheip_shell::{caldav::{Found, RemoteCal}, ctl_accounts, ctl_caldav::{self, Checked, Part}, ctl_settings, perms, store::{Account, CardChange, Contact, Pending, PhoneNumber, Sent}};
    let window = ctx.window.clone();
    let (w, h) = (w_px() as f32 / 2.0, h_px() as f32 / 2.0);
    let wide = w >= 540.0 && w > h * 1.05;
    // the page: its middle, and where its rows begin
    let (cx, top) = if wide { let l = 400.0f32.min(w * 0.46); (l + (w - l) / 2.0, 92.0) } else { (w / 2.0, 132.0) };
    let set = ui.global::<Settings>();
    let press = |ctx: &Ctx, x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerPressed { position, button: slint::platform::PointerEventButton::Left });
        ctx.advance(200);
        window.dispatch_event(WindowEvent::PointerReleased { position, button: slint::platform::PointerEventButton::Left });
        ctx.advance(500);
    };
    let scroll = |ctx: &Ctx, by: f32| {
        window.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(cx, h - 40.0), delta_x: 0.0, delta_y: by });
        ctx.advance(300);
    };
    // a tap on the row with this key. The rows above it have no text that wraps
    let tap = |ctx: &Ctx, key: &str| {
        let mut y = 0.0;
        for r in set.get_rows().iter() {
            let tall = match r.kind {
                0 => 48.0,
                // a note of one line
                8 => 41.0,
                _ if r.subtitle.is_empty() && r.fault.is_empty() => 60.0,
                _ => 76.0,
            };
            if r.key == key {
                y += tall / 2.0;
                break;
            }
            y += tall + 2.0;
        }
        scroll(ctx, 4000.0);
        let over = (top + y - (h - 60.0)).max(0.0);
        if over > 0.0 {
            scroll(ctx, -over);
        }
        press(ctx, cx, top + y - over);
    };
    let row = |key: &str| set.get_rows().iter().find(|r| r.key == key);
    // messages come one after another, by the real clock
    let wait_for = |text: &str| {
        for _ in 0..6 {
            if ui.global::<Shell>().get_toast().contains(&cheip_shell::i18n::tr(text)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(3100));
            ctl_caldav::pump();
        }
    };
    let list = |names: &[(&str, bool)], at: &str| Found {
        principal: format!("https://dav.example.org/p/{at}/"),
        home: format!("https://dav.example.org/{at}/"),
        calendars: names.iter().map(|(n, w)| RemoteCal { href: format!("https://dav.example.org/{at}/{n}/"), name: n.to_string(), writable: *w, ..Default::default() }).collect(),
    };
    let account = |label: &str, user: &str, cals: Option<&Found>, books: Option<&Found>| {
        let mut s = st.borrow_mut();
        let now = chrono::Local::now().timestamp();
        let id = s.store.add_account(Account { kind: "caldav".into(), label: label.into(), user: user.into(), server: "https://dav.example.org/".into(), cal: cals.is_some(), contacts: books.is_some(), last_sync: now, card_sync: now, ..Default::default() });
        if let Some(f) = cals {
            let _ = s.store.set_account_cals(&id, &f.calendars);
        }
        if let Some(f) = books {
            s.store.set_books(&id, &f.calendars);
        }
        id
    };
    let edit = |id: &str, f: &dyn Fn(&mut Account)| f(st.borrow_mut().store.data.accounts.iter_mut().find(|a| a.id == id).unwrap());
    let is = |id: &str| st.borrow().store.data.accounts.iter().find(|a| a.id == id).map(|a| (a.cal, a.contacts));
    let key = |part: &str, id: &str| format!("acc:part:{part}:{id}");
    let long = "Wolfeschlegelsteinhausenbergerdorffwelchevoralternwarengewis";
    let cals = list(&[("Home", true), ("Team", false)], "cal");
    let books = list(&[("Personal", true), ("Company directory", false), (long, true)], "card");
    let one = list(&[("Personal", true)], "card");

    for (theme, tail) in [(0, ""), (1, "-light")] {
        ui.global::<Style>().invoke_set_theme(theme);
        controller::open_settings_page(ui, "accounts");
        ctx.advance(600);
        let snap = |ctx: &mut Ctx, name: &str| {
            ctx.advance(3200);
            ctx.shot(&format!("{name}{tail}"));
        };
        let page = |ctx: &mut Ctx, id: &str| {
            controller::open_settings_page(ui, "accounts");
            set.invoke_row_clicked(format!("nav:account:{id}").into());
            ctx.advance(600);
            scroll(ctx, 4000.0);
        };
        // no page of before can be seen behind it
        set.invoke_row_clicked("act:accadd".into());
        ctx.advance(600);
        set.set_acc_error("No calendars or contacts found at this address".into());
        snap(ctx, "add-neither");
        set.invoke_acc_close();

        // what adding gives: both, or one with the reason for the other
        for (name, c, b) in [
            ("added-both", Ok(cals.clone()), Ok(one.clone())),
            ("added-calendars", Ok(cals.clone()), Err(ctl_caldav::none_found(Part::Contacts))),
            ("added-contacts-failed", Ok(cals.clone()), Err("The server did not answer".to_string())),
            ("added-contacts", Err(ctl_caldav::none_found(Part::Calendar)), Ok(books.clone())),
        ] {
            controller::open_settings_page(ui, "accounts");
            let id = account("dav.example.org", "ada", c.as_ref().ok(), b.as_ref().ok());
            edit(&id, &|a| (a.last_sync, a.card_sync) = (0, 0));
            ctl_accounts::show_added(ui, &st.borrow(), &id, &Checked { calendars: c, books: b });
            ctx.advance(700);
            if name == "added-both" {
                wait_for("Account added");
                ctx.advance(500);
                ctx.shot(&format!("{name}-toast{tail}"));
            }
            snap(ctx, name);
            let _ = st.borrow_mut().store.remove_account(&id);
        }

        // contacts off: on with a tap, while it looks, not found, found
        let id = account("Fastmail", "ada@example.org", Some(&cals), None);
        let (cal, con) = (key("calendar", &id), key("contacts", &id));
        page(ctx, &id);
        snap(ctx, "contacts-off");
        // no vault here, so no password to look with: it says so
        tap(ctx, &con);
        check("on without a password: it stays off and says why", is(&id) == Some((true, false)) && row(&con).is_some_and(|r| !r.on && !r.fault.is_empty()));
        snap(ctx, "contacts-no-password");
        let n = ctl_accounts::look_begins(ui, &id, Part::Contacts).unwrap();
        check("the switch is on while it looks", row(&con).is_some_and(|r| r.on && r.busy) && is(&id) == Some((true, false)));
        snap(ctx, "contacts-looking");
        check("one look at a time", ctl_accounts::look_begins(ui, &id, Part::Calendar).is_none());
        // the note under it makes the row higher: the tap knows
        tap(ctx, &con);
        check("a tap while it looks: off again", row(&con).is_some_and(|r| !r.on));
        ctl_accounts::looked(n, Ok(books.clone()));
        check("the late answer does nothing", is(&id) == Some((true, false)) && st.borrow().store.data.books.is_empty());
        let n = ctl_accounts::look_begins(ui, &id, Part::Contacts).unwrap();
        ctl_accounts::looked(n, Err("The server did not answer".into()));
        check("nothing found: it stays off", is(&id) == Some((true, false)));
        snap(ctx, "contacts-look-failed");
        let n = ctl_accounts::look_begins(ui, &id, Part::Contacts).unwrap();
        ctl_accounts::looked(n, Ok(books.clone()));
        check("found: contacts are on", is(&id) == Some((true, true)) && row(&con).is_some_and(|r| r.on));
        // its first sync had no password either
        edit(&id, &|a| { a.card_sync = a.last_sync; a.error.clear() });
        ctl_settings::refresh(ui);
        scroll(ctx, 4000.0);
        snap(ctx, "both-on");
        scroll(ctx, -4000.0);
        snap(ctx, "books");
        // sideways they are above that
        scroll(ctx, 4000.0);
        scroll(ctx, if wide { -430.0 } else { -200.0 });
        snap(ctx, "books-list");
        // the read only one started hidden
        let hidden = st.borrow().store.data.books.iter().find(|b| !b.shown).map(|b| (b.id.clone(), b.writable));
        check("the read only address book starts hidden", hidden.as_ref().is_some_and(|b| !b.1));
        let hidden = format!("acc:book:{}", hidden.unwrap().0);
        tap(ctx, &hidden);
        check("a tap shows it", row(&hidden).is_some_and(|r| r.on) && st.borrow().store.data.books.iter().all(|b| b.shown));
        tap(ctx, &hidden);
        check("and hides it", row(&hidden).is_some_and(|r| !r.on));

        // errors, one and both
        edit(&id, &|a| { a.error.clear(); a.card_error = "The server did not answer".into() });
        page(ctx, &id);
        snap(ctx, "one-error");
        edit(&id, &|a| a.error = "Wrong username or password".into());
        page(ctx, &id);
        snap(ctx, "both-errors");
        set.invoke_back();
        snap(ctx, "list-both-errors");
        edit(&id, &|a| { a.error.clear(); a.card_error.clear() });
        // the network permission of Phone
        perms::set("phone", "net", false);
        page(ctx, &id);
        snap(ctx, "no-permission");
        perms::set("phone", "net", true);
        ctl_caldav::hold(&id, &ctl_caldav::PARTS);
        page(ctx, &id);
        snap(ctx, "syncing");
        if wide {
            scroll(ctx, -200.0);
            snap(ctx, "syncing-wheel");
        }
        // a new password that one part did not take
        set.invoke_row_clicked(format!("act:accpass:{id}").into());
        ctx.advance(600);
        check("the sheet for the password is open", set.get_acc_open());
        ctl_accounts::show_changed(ui, &[(Part::Contacts, "The server did not answer".into())]);
        check("it is closed after the change", !set.get_acc_open());
        wait_for("Password changed");
        ctx.advance(500);
        check("it says which part did not take it", ui.global::<Shell>().get_toast().contains("Contacts: The server") || std::env::var("CHEIP_LANG").is_ok());
        ctx.shot(&format!("password-changed{tail}"));

        // the questions: changes of both wait
        {
            let mut s = st.borrow_mut();
            let c = s.store.data.account_cals.iter().find(|c| c.account == id).unwrap().id.clone();
            let b = s.store.data.books.iter().find(|b| b.account == id).unwrap().id.clone();
            for n in 1..3 {
                s.store.queue(Pending { cal: c.clone(), href: format!("https://dav.example.org/cal/Home/{n}.ics"), op: "put".into(), ..Default::default() });
            }
            s.store.data.card_changes.push(CardChange { seq: 900, contact: 900, book: b.clone(), op: "delete".into(), ..Default::default() });
            for (n, name) in ["Ada Lovelace", "Grace Hopper", long, "Alan Turing", "Mary Somerville"].iter().enumerate() {
                let contact = 901 + n as i64;
                s.store.data.contacts.push(Contact { id: contact, going: b.clone(), ..Contact::new(name, vec![PhoneNumber::new("+39 333 555 0100", "mobile")]) });
                s.store.data.card_changes.push(CardChange { seq: contact, contact, book: b.clone(), op: "put".into(), is_new: true, ..Default::default() });
            }
        }
        page(ctx, &id);
        set.invoke_row_clicked(format!("act:accask:{id}").into());
        snap(ctx, "ask-remove");
        set.invoke_acc_close();
        ctx.advance(300);
        tap(ctx, &cal);
        check("calendar off asks first", !set.get_acc_ask_id().is_empty() && is(&id) == Some((true, true)));
        snap(ctx, "ask-calendar-off");
        ui.invoke_hw_back();
        ctx.advance(300);
        check("back closes the question, not the page", set.get_acc_ask_id().is_empty() && row(&cal).is_some_and(|r| r.on));
        tap(ctx, &con);
        check("contacts off asks first", !set.get_acc_ask_id().is_empty() && is(&id) == Some((true, true)));
        snap(ctx, "ask-contacts-off");
        set.invoke_turn_off_part(set.get_acc_ask_id());
        check("turned off, and nothing waits for it", is(&id) == Some((true, false)) && st.borrow().store.data.card_changes.is_empty() && st.borrow().store.data.books.is_empty());
        check("those the server did not have are the phone's own", st.borrow().store.data.contacts.iter().filter(|c| c.id > 900 && c.going.is_empty()).count() == 5);
        wait_for("Ada Lovelace");
        ctx.advance(500);
        let told = ui.global::<Shell>().get_toast();
        check("three of their names are told", told.contains("Ada Lovelace") && told.contains(long) && !told.contains("Alan Turing"));
        ctx.shot(&format!("contacts-back{tail}"));
        st.borrow_mut().store.data.contacts.retain(|c| c.id < 900);
        st.borrow_mut().store.data.pending.clear();
        scroll(ctx, 4000.0);
        tap(ctx, &cal);
        check("nothing waits: off at once", set.get_acc_ask_id().is_empty() && is(&id) == Some((false, false)));
        check("no Sync now for an account that is not used", row(&format!("act:accsync:{id}")).is_none());
        scroll(ctx, 4000.0);
        snap(ctx, "not-used");
        // without the Calendar app its switch does not go on
        controller::REMOVED.lock().unwrap().push("calendar".into());
        page(ctx, &id);
        tap(ctx, &cal);
        check("no Calendar app: its switch stays off", row(&cal).is_some_and(|r| r.kind == 9 && !r.on && !r.subtitle.is_empty()) && is(&id) == Some((false, false)));
        set.invoke_row_toggled(cal.as_str().into(), true);
        check("nor by another way", is(&id) == Some((false, false)) && row(&cal).is_some_and(|r| !r.on && !r.busy));
        snap(ctx, "no-calendar-app");
        controller::REMOVED.lock().unwrap().retain(|a| a != "calendar");
        let _ = st.borrow_mut().store.remove_account(&id);
        let id = account(long, &format!("{long}@example.org"), Some(&cals), Some(&books));
        page(ctx, &id);
        snap(ctx, "long-names");
        set.invoke_row_clicked(format!("act:accask:{id}").into());
        snap(ctx, "ask-remove-long");
        set.invoke_acc_close();
        // the most it can say at once: sideways it scrolls to its buttons
        {
            let mut s = st.borrow_mut();
            let c = s.store.data.account_cals.iter().find(|c| c.account == id).unwrap().id.clone();
            let b = s.store.data.books.iter().find(|b| b.account == id).unwrap().id.clone();
            s.store.queue(Pending { cal: c.clone(), href: "lost".into(), op: "put".into(), ..Default::default() });
            s.store.data.card_changes.push(CardChange { seq: 900, contact: 900, book: b.clone(), op: "delete".into(), ..Default::default() });
            for (n, tried) in [(1, false), (2, true)] {
                let e = s.store.add_event_full("2030-01-01", "09:00", "New", 0);
                let e = s.store.data.events.iter_mut().find(|x| x.id == e).unwrap();
                (e.cal, e.href) = (c.clone(), format!("new{n}"));
                s.store.queue(Pending { cal: c.clone(), href: format!("new{n}"), op: "put".into(), own: true, is_new: true, tried, ..Default::default() });
                let contact = 900 + n;
                s.store.data.contacts.push(Contact { id: contact, going: b.clone(), ..Contact::new("New", vec![]) });
                s.store.data.card_changes.push(CardChange { seq: contact, contact, book: b.clone(), op: "put".into(), is_new: true, sent: if tried { vec![Sent::Delete] } else { vec![] }, ..Default::default() });
            }
        }
        set.invoke_row_clicked(format!("act:accask:{id}").into());
        check("it names all that waits", set.get_acc_ask_text().split_once("\n\n").is_some_and(|t| t.1.lines().count() == 6));
        snap(ctx, "ask-remove-most");
        window.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(w / 2.0, h / 2.0), delta_x: 0.0, delta_y: -400.0 });
        snap(ctx, "ask-remove-most-end");
        set.invoke_remove_account(id.as_str().into());
        check("removed, and the new ones are the phone's own", is(&id).is_none() && st.borrow().store.data.contacts.iter().filter(|c| c.id > 900 && c.going.is_empty()).count() == 2);
        st.borrow_mut().store.data.contacts.retain(|c| c.id < 900);
        st.borrow_mut().store.data.events.retain(|e| e.title != "New");
        let id = account(long, &format!("{long}@example.org"), Some(&cals), Some(&books));
        page(ctx, &id);
        set.invoke_back();
        snap(ctx, "list-long");
        let _ = st.borrow_mut().store.remove_account(&id);
    }
    ui.global::<Style>().invoke_set_theme(0);
}

/// Accounts in the Calendar: their events, the event sheet with its
/// calendars, a series read only, and the switches in Other calendars
fn calendar_account_shots(ctx: &mut Ctx, ui: &AppWindow, st: &controller::Shared) {
    use cheip_shell::{caldav::RemoteCal, ics::IcsEvent, store::Account};
    let window = ctx.window.clone();
    let tap = |ctx: &Ctx, x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerPressed { position, button: slint::platform::PointerEventButton::Left });
        // a list that scrolls waits to see if it is a drag
        ctx.advance(200);
        window.dispatch_event(WindowEvent::PointerReleased { position, button: slint::platform::PointerEventButton::Left });
    };
    let add = |label: &str, user: &str, cals: &[(&str, bool, &str)]| {
        let mut s = st.borrow_mut();
        let id = s.store.add_account(Account { kind: "caldav".into(), label: label.into(), user: user.into(), server: "https://dav.example.org/".into(), cal: true, ..Default::default() });
        let cals: Vec<RemoteCal> = cals.iter().map(|(n, w, c)| RemoteCal { href: format!("https://dav.example.org/{id}/{n}/"), name: n.to_string(), writable: *w, color: c.to_string(), ..Default::default() }).collect();
        let _ = s.store.set_account_cals(&id, &cals);
        let ids: Vec<String> = s.store.data.account_cals.iter().filter(|c| c.account == id).map(|c| c.id.clone()).collect();
        ids
    };
    let ev = |n: &str, date: &str, time: &str, end: &str, title: &str, place: &str, repeats: bool| {
        (format!("https://dav.example.org/{n}{date}.ics"), IcsEvent { uid: n.into(), date: date.into(), time: time.into(), end: end.into(), title: title.into(), place: place.into(), alarm: (n == "lunch").then_some(30), repeats, ..Default::default() })
    };
    // no account and no link yet
    let links = std::mem::take(&mut st.borrow_mut().store.data.cal_links);
    ui.global::<Cal>().set_import_open(false);
    ui.global::<Cal>().invoke_open_links();
    ctx.advance(800);
    ctx.shot("other-calendars-empty");
    st.borrow_mut().store.data.cal_links = links;
    let cals = add("Fastmail", "ada@example.org", &[("Personal", true, "#3a86ff"), ("Team", false, "#e76f51")]);
    {
        let mut s = st.borrow_mut();
        let mut own = vec![ev("lunch", "2027-03-10", "12:30", "13:30", "Lunch with Grace", "Riverside Cafe", false)];
        own.extend(["2027-03-10", "2027-03-17", "2027-03-24"].map(|d| ev("yoga", d, "08:00", "09:00", "Yoga", "", true)));
        s.store.set_account_events(&cals[0], &own);
        s.store.set_account_events(&cals[1], &[ev("review", "2027-03-10", "15:00", "16:00", "Quarterly review", "Room 2", false)]);
        controller::push_calendar(ui, &s);
    }
    let cal = ui.global::<Cal>();
    let sz = ui.window().size().to_logical(ui.window().scale_factor());
    // the card number `n` of the day
    let card = |ctx: &Ctx, n: f32| {
        if sz.width > sz.height {
            tap(ctx, sz.width * 0.55 + 100.0, 76.0 + 50.0 + 36.0 + n * 80.0);
        } else {
            let rows = ui.global::<Cal>().get_cells().iter().map(|c| c.row).max().unwrap_or(4) + 1;
            tap(ctx, 180.0, 124.0 + rows as f32 * 46.0 + 10.0 + 50.0 + 36.0 + n * 80.0);
        }
    };
    cal.set_links_open(false);
    cal.invoke_today();
    (0..4).for_each(|_| cal.invoke_next_month());
    cal.invoke_select(10);
    for (theme, tail) in [(0, ""), (1, "-light")] {
        ui.global::<Style>().invoke_set_theme(theme);
        let snap = |ctx: &mut Ctx, name: &str| {
            ctx.advance(800);
            ctx.shot(&format!("{name}{tail}"));
        };
        snap(ctx, "calendar-account");
        card(ctx, 1.0);
        snap(ctx, "calendar-editor");
        cal.set_choosing(true);
        snap(ctx, "calendar-editor-picker");
        cal.set_choosing(false);
        ctx.advance(400);
        // the title written in: the keyboard is open
        let sheet = 396.0 + if sz.width >= 600.0 { 0.0 } else { 68.0 };
        tap(ctx, 120.0, sz.height - f32::min(sheet, sz.height - 40.0) + 114.0);
        snap(ctx, "calendar-editor-keyboard");
        cal.set_editing(-2);
        window.dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
        snap(ctx, "calendar-editor-closed");
        card(ctx, 0.0);
        snap(ctx, "calendar-repeating-view");
        cal.set_viewing(false);
        cal.invoke_open_links();
        snap(ctx, "other-calendars-accounts");
        cal.set_links_open(false);
    }
    // more accounts: the same names again, long ones, no colour
    let more = add("cloud.example.org", "ada", &[("Personal", true, ""), ("School holidays and trips of the whole family", true, "#ffd60a"), ("Birthdays", true, "#101010"), ("Work", true, "#f5f5f5"), ("Garden", true, "#2a9d8f"), ("Music", true, "#8338ec")]);
    {
        let mut s = st.borrow_mut();
        s.store.set_account_events(&more[0], &[ev("call", "2027-03-10", "07:45", "08:00", "Call the dentist", "", false)]);
        s.store.set_account_events(&more[1], &[ev("trip", "2027-03-10", "07:30", "16:00", "Museum trip", "City museum", false)]);
        controller::push_calendar(ui, &s);
    }
    for (theme, tail) in [(1, "-light"), (0, "")] {
        ui.global::<Style>().invoke_set_theme(theme);
        let snap = |ctx: &mut Ctx, name: &str| {
            ctx.advance(800);
            ctx.shot(&format!("{name}{tail}"));
        };
        snap(ctx, "calendar-two-accounts");
        card(ctx, 0.0);
        snap(ctx, "calendar-editor-long-name");
        cal.set_choosing(true);
        snap(ctx, "calendar-picker-many");
        cal.set_choosing(false);
        cal.set_editing(-2);
        cal.invoke_open_links();
        snap(ctx, "other-calendars-many");
        cal.set_links_open(false);
    }
    // two calendars off: their events go
    cal.invoke_set_shown(cals[0].as_str().into(), false);
    cal.invoke_set_shown(more[1].as_str().into(), false);
    ctx.advance(800);
    ctx.shot("calendar-hidden");
    cal.invoke_open_links();
    ctx.advance(800);
    ctx.shot("other-calendars-hidden");
    cal.invoke_open_accounts();
    ctx.advance(1200);
    ctx.shot("calendar-to-settings");
}

/// Contacts of an account in the Phone app: the list, the sheets, the form
/// with "Saved in" and its picker, and what is left when a sync takes the
/// contact away. Taps as a finger would; each CHECK line says if it did
/// what it should
fn phone_account_shots(ctx: &mut Ctx, ui: &AppWindow, st: &controller::Shared) {
    use cheip_shell::{caldav::{RemoteCal, SyncOut}, ctl_comm, store::{Account, PhoneNumber}, vcard};
    let window = ctx.window.clone();
    let press = |ctx: &Ctx, x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerPressed { position, button: slint::platform::PointerEventButton::Left });
        // a list that scrolls waits to see if it is a drag
        ctx.advance(200);
        window.dispatch_event(WindowEvent::PointerReleased { position, button: slint::platform::PointerEventButton::Left });
        ctx.advance(700);
    };
    let (w, h) = (w_px() as f32 / 2.0, h_px() as f32 / 2.0);
    let land = w > h;
    let (cx, top) = if land { (88.0, 72.0) } else { (0.0, 96.0) };
    let p = ui.global::<Phone>();
    let account = |label: &str, books: &[(&str, bool)]| -> Vec<String> {
        let mut s = st.borrow_mut();
        let id = s.store.add_account(Account { kind: "caldav".into(), label: label.into(), user: "ada@example.org".into(), server: "https://dav.example.org/".into(), contacts: true, ..Default::default() });
        let list: Vec<RemoteCal> = books.iter().map(|(n, w)| RemoteCal { href: format!("https://dav.example.org/{id}/{n}/"), name: n.to_string(), writable: *w, ..Default::default() }).collect();
        s.store.set_books(&id, &list);
        s.store.data.books.iter_mut().for_each(|b| b.shown = true);
        s.store.data.books.iter().filter(|b| b.account == id).map(|b| b.id.clone()).collect()
    };
    let bring = |book: &str, people: &[(&str, &[(&str, &str)])]| {
        let mut s = st.borrow_mut();
        let cards = people.iter().map(|(name, numbers)| {
            let shown = vcard::Shown { name: name.to_string(), numbers: numbers.iter().map(|(n, l)| PhoneNumber::new(n, l)).collect() };
            let slug: String = name.bytes().map(|b| format!("{b:02x}")).collect();
            (format!("https://dav.example.org/{book}/{slug}.vcf"), "e".to_string(), vcard::write_card(&format!("{book}-{slug}"), &shown))
        });
        s.store.take_cards(book, &SyncOut { fetched: cards.collect(), ..Default::default() });
        ctl_comm::push(ui, &s);
    };
    let id = |name: &str| st.borrow().store.people().find(|c| c.name == name).map_or(0, |c| c.id as i32);
    let sheet = |name: &str| {
        p.set_sheet(p.invoke_lookup(id(name), "".into()));
        p.set_sheet_open(true);
    };
    let book_of = |name: &str| st.borrow().store.people().find(|c| c.name == name).map(|c| c.book.to_string());

    // no account: the form as it always was
    p.invoke_form_start(0, "".into());
    ctx.advance(800);
    ctx.shot("form-no-account");
    check("no account: no place in the form", !p.get_form_place());
    p.set_adding(false);

    let books = account("Fastmail", &[("Personal", true), ("Company", false)]);
    let many: Vec<(String, &str)> = (1..=12).map(|i| (format!("+39 02 5550 {i:04}"), ["mobile", "home", "work", "other"][i % 4])).collect();
    let many: Vec<(&str, &str)> = many.iter().map(|(n, l)| (n.as_str(), *l)).collect();
    let long = "Wolfeschlegelsteinhausenbergerdorffwelchevoralternwarengewis";
    bring(&books[0], &[
        ("Ada Lovelace", &[("+39 333 555 0101", "mobile"), ("02 555 0102", "work")]),
        ("Grace Hopper", &[("+1 212 555 0103", "mobile")]),
        (long, &[("+49 30 5550104", "work")]),
        ("ليلى الحداد", &[("+961 1 555 010", "mobile")]),
        ("Switchboard", &many),
    ]);
    bring(&books[1], &[("Reception", &[("+39 02 555 0100", "work")])]);

    for (theme, tail) in [(0, ""), (1, "-light")] {
        ui.global::<Style>().invoke_set_theme(theme);
        let snap = |ctx: &mut Ctx, name: &str| {
            ctx.advance(800);
            ctx.shot(&format!("{name}{tail}"));
        };
        snap(ctx, "list");
        for (who, name) in [("Grace Hopper", "sheet-account"), ("Reception", "sheet-read-only"), ("Andrea", "sheet-phone"), ("Ada Lovelace", "sheet-two-numbers"), (long, "sheet-long-name"), ("Switchboard", "sheet-12-numbers")] {
            sheet(who);
            snap(ctx, name);
            p.set_sheet_open(false);
            ctx.advance(400);
        }
        p.invoke_form_start(0, "".into());
        snap(ctx, "form-new");
        p.set_book_choosing(true);
        snap(ctx, "form-picker");
        p.set_book_choosing(false);
        p.invoke_form_start(id("Grace Hopper"), "".into());
        snap(ctx, "form-account");
        p.invoke_form_start(id("Andrea"), "".into());
        snap(ctx, "form-phone");
        // sideways the place is under the edge
        window.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(w / 2.0, h - 60.0), delta_x: 0.0, delta_y: -900.0 });
        snap(ctx, "form-phone-end");
        p.set_adding(false);
        ctx.advance(400);
    }
    ui.global::<Style>().invoke_set_theme(0);

    // the taps. The first row is Marco, the favourite
    press(ctx, cx + (w - cx) / 2.0, top + 84.0);
    check("a tap opens the sheet", p.get_sheet_open() && p.get_sheet().name == "Marco");
    ui.invoke_hw_back();
    ctx.advance(500);
    check("back closes the sheet", !p.get_sheet_open() && ui.global::<Shell>().get_app_open());
    // an account's contact with one number: its sheet is 404 high
    let sheet_top = h - 404.0f32.min(h - 40.0);
    let action = |n: f32| (12.0 + (w - 24.0) * (n * 2.0 + 1.0) / 10.0, sheet_top + 218.0 + 24.0);
    let star = |name: &str| st.borrow().store.people().any(|c| c.name == name && c.favorite);
    sheet("Grace Hopper");
    ctx.advance(800);
    press(ctx, action(2.0).0, action(2.0).1);
    check("star: on, in the store and in the sheet", star("Grace Hopper") && p.get_sheet().favorite);
    check("star: nothing waits to be sent", st.borrow().store.data.card_changes.is_empty());
    ctx.shot("tap-star");
    press(ctx, action(3.0).0, action(3.0).1);
    check("edit opens the form", p.get_adding() && p.get_form_name() == "Grace Hopper" && !p.get_sheet_open());
    check("in an account the place cannot be chosen", p.get_form_place() && !p.get_form_movable());
    press(ctx, w - 50.0, 56.0);
    check("save without a change sends nothing", !p.get_adding() && st.borrow().store.data.card_changes.is_empty());

    // a contact of the phone moves with the picker, and only on Save
    p.invoke_form_start(id("Andrea"), "".into());
    ctx.advance(800);
    if land {
        p.set_book_choosing(true);
        ctx.advance(700);
    } else {
        press(ctx, w / 2.0, 204.0 + 3.0 * 64.0 + 44.0 + 12.0 + 30.0);
    }
    check("the row opens the picker", p.get_book_choosing());
    ui.invoke_hw_back();
    ctx.advance(500);
    check("back closes the picker, not the form", !p.get_book_choosing() && p.get_adding());
    p.set_book_choosing(true);
    ctx.advance(700);
    let n = p.get_form_books().row_count() as f32;
    press(ctx, w / 2.0, h - (84.0 + n * 64.0).min(h - 40.0) + 68.0 + 64.0 + 32.0);
    check("a tap picks the address book", !p.get_book_choosing() && p.get_form_book().id == books[0].as_str());
    check("the choice alone moves nothing", book_of("Andrea").as_deref() == Some(""));
    ctx.shot("tap-picked");
    press(ctx, w - 50.0, 56.0);
    check("save moves it", !p.get_adding() && book_of("Andrea").as_deref() == Some(books[0].as_str()));
    // back leaves the form
    p.invoke_form_start(0, "".into());
    p.set_country_picking(true);
    ctx.advance(500);
    ui.invoke_hw_back();
    check("back closes the countries first", !p.get_country_picking() && p.get_adding());
    ui.invoke_hw_back();
    check("back closes the form", !p.get_adding() && ui.global::<Shell>().get_app_open());
    ctx.advance(500);

    // the book of a new contact goes, and then this phone is chosen by hand:
    // the next one starts there
    p.invoke_form_start(0, "+39 333 555 0199".into());
    p.set_form_book(p.get_form_books().row_data(1).unwrap());
    st.borrow_mut().store.data.books[0].shown = false;
    ctl_comm::push(ui, &st.borrow());
    st.borrow_mut().store.data.books[0].shown = true;
    ctl_comm::push(ui, &st.borrow());
    check("without its book the form falls back to this phone", p.get_adding() && p.get_form_book().id.is_empty());
    p.set_book_choosing(true);
    ctx.advance(700);
    let n = p.get_form_books().row_count() as f32;
    press(ctx, w / 2.0, h - (84.0 + n * 64.0).min(h - 40.0) + 68.0 + 32.0);
    check("a tap picks this phone", !p.get_book_choosing() && p.get_form_book().id.is_empty());
    check("that is remembered", p.invoke_save_contact(0, "Fay".into()) && st.borrow().store.data.prefs.get("phone_book").is_some_and(String::is_empty));
    p.set_adding(false);
    {
        let fay = id("Fay");
        let mut s = st.borrow_mut();
        s.store.remove_person(fay.into());
        s.store.data.prefs.remove("phone_book");
        ctl_comm::push(ui, &s);
    }
    ctx.advance(500);

    // delete: asks, then the contact goes
    sheet("Grace Hopper");
    ctx.advance(800);
    if land {
        window.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(w / 2.0, h - 60.0), delta_x: 0.0, delta_y: -400.0 });
        ctx.advance(300);
    }
    let y = if land { h - 404.0 + 314.0 + 26.0 } else { sheet_top + 314.0 + 26.0 };
    press(ctx, w / 2.0, y);
    ctx.shot("tap-delete-ask");
    check("delete asks first", id("Grace Hopper") != 0);
    press(ctx, w * 0.75, y);
    check("delete", id("Grace Hopper") == 0 && !p.get_sheet_open() && st.borrow().store.data.card_changes.iter().any(|c| c.is_delete()));

    // a sync while a sheet or the form is open
    sheet("Reception");
    ctx.advance(500);
    let (ada, desk) = (id("Ada Lovelace"), id("Reception"));
    let gone = |book: &str, id: i32| {
        let mut s = st.borrow_mut();
        let href = s.store.cards.contacts.iter().find(|c| c.id == i64::from(id)).unwrap().href.clone();
        s.store.take_cards(book, &SyncOut { removed: vec![href], ..Default::default() });
        ctl_comm::push(ui, &s);
    };
    gone(&books[1], desk);
    check("the sheet closes when its contact goes", !p.get_sheet_open());
    p.invoke_form_start(ada, "".into());
    ctx.advance(600);
    gone(&books[0], ada);
    check("the form stays when its contact goes", p.get_adding() && p.get_form_id() == ada);
    press(ctx, w - 50.0, 56.0);
    check("save adds nothing by itself", p.get_adding() && p.get_form_id() == 0 && id("Ada Lovelace") == 0);
    ctx.shot("form-contact-gone");
    ctx.advance(3200);
    press(ctx, w - 50.0, 56.0);
    check("a second save adds it as a new one", !p.get_adding() && id("Ada Lovelace") != 0);

    // more places than fit, with long names
    account("cloud.example.org", &[(long, true), ("Family", true), ("Football club", true), ("Work", true), ("", true), ("School", true), ("Neighbours", true)]);
    p.invoke_form_start(0, "".into());
    ctx.advance(600);
    let last = p.get_form_books().row_data(2).unwrap();
    p.set_form_book(last);
    ctx.advance(300);
    ctx.shot("form-long-book");
    p.set_book_choosing(true);
    ctx.advance(800);
    ctx.shot("form-picker-many");
    p.set_book_choosing(false);
    p.set_adding(false);

    // the longest name in the line that says it is read only
    st.borrow_mut().store.data.books.iter_mut().filter(|b| b.name == long).for_each(|b| b.writable = false);
    let long_book = st.borrow().store.data.books.iter().find(|b| b.name == long).unwrap().id.clone();
    bring(&long_book, &[("Front desk", &[("+39 02 555 0199", "work")])]);
    sheet("Front desk");
    ctx.advance(800);
    ctx.shot("sheet-read-only-long");
    p.set_sheet_open(false);
    ctx.advance(500);

    // the app is closed: nothing is drawn for it until it opens again
    let shell = ui.global::<Shell>();
    shell.invoke_close_app();
    ctx.advance(900);
    let had = p.get_contacts().row_count();
    bring(&books[0], &[("Closed", &[("+39 347 556 7788", "mobile")])]);
    check("closed: a sync does not build the list", p.get_contacts().row_count() == had);
    shell.invoke_open_app("phone".into(), 152.0, 300.0, 56.0);
    ctx.advance(1200);
    let same = |ui: &AppWindow| {
        let s = st.borrow();
        ui.global::<Phone>().get_recents().iter().all(|r| s.store.contact_name(&r.number).map_or(!r.known, |n| r.known && r.name == n.as_str()))
    };
    check("opened: the list is there", p.get_contacts().iter().any(|c| c.name == "Closed"));
    check("opened: the names in Recents are right", p.get_recents().row_count() > 0 && same(ui));
    bring(&books[0], &[("Aa closing", &[("+39 340 77", "mobile")])]);
    check("open: a sync shows at once", p.get_contacts().iter().any(|c| c.name == "Aa closing"));
    // closed and opened again before the window is gone
    shell.invoke_close_app();
    ctx.advance(60);
    bring(&books[0], &[("Quick", &[("+39 340 78", "mobile")])]);
    shell.invoke_open_app("phone".into(), 152.0, 300.0, 56.0);
    ctx.advance(1200);
    check("opened again while it closes: the list is there", p.get_contacts().iter().any(|c| c.name == "Quick"));
    // the same with the screen off
    shell.set_screen_off(true);
    ctx.advance(300);
    bring(&books[0], &[("Night", &[("+39 340 79", "mobile")])]);
    let there = |name: &str| p.get_contacts().iter().any(|c| c.name == name);
    check("screen off: a sync does not build the list", !there("Night"));
    shell.set_screen_off(false);
    ctx.advance(600);
    check("screen on again: the list is there", there("Night"));
    p.set_tab(2);
    ctx.advance(400);

    // thousands
    let names: Vec<String> = (0..2000).map(|i| format!("{}{} {i:04}", (b'A' + (i % 26) as u8) as char, ["nna", "oris", "mil"][i % 3])).collect();
    let numbers: Vec<String> = (0..2000).map(|i| format!("+39 340 {i:07}")).collect();
    let row: Vec<[(&str, &str); 1]> = numbers.iter().map(|n| [(n.as_str(), "mobile")]).collect();
    let people: Vec<(&str, &[(&str, &str)])> = names.iter().zip(&row).map(|(n, r)| (n.as_str(), &r[..])).collect();
    p.set_tab(0);
    ctx.advance(400);
    bring(&books[0], &people);
    let t = std::time::Instant::now();
    ctl_comm::push_phone(ui, &st.borrow());
    println!("PHONE {} contacts, pushed again in {:.0} ms on this PC", p.get_contacts().row_count(), t.elapsed().as_secs_f64() * 1000.0);
    let t = std::time::Instant::now();
    p.set_tab(2);
    ctx.advance(16);
    println!("PHONE list opened in {:.0} ms on this PC", t.elapsed().as_secs_f64() * 1000.0);
    let scroll = |ctx: &Ctx, by: f32| {
        window.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(cx + 100.0, top + 100.0), delta_x: 0.0, delta_y: by });
        ctx.advance(300);
    };
    scroll(ctx, -30000.0);
    ctx.shot("many-middle");
    // a sync changes the list: it stays where it was
    let under = |ctx: &Ctx| {
        press(ctx, cx + 100.0, top + 200.0);
        let name = p.get_sheet().name.to_string();
        let open = p.get_sheet_open();
        p.set_sheet_open(false);
        ctx.advance(500);
        if open { name } else { String::new() }
    };
    let before = under(ctx);
    bring(&books[0], &[("Zz last", &[("+39 340 9", "mobile")])]);
    ctx.advance(300);
    check("the list stays when a contact comes at the end", !before.is_empty() && under(ctx) == before);
    bring(&books[0], &[("Aaron first", &[("+39 340 8", "mobile")])]);
    ctx.advance(300);
    check("the list stays when a contact comes at the top", under(ctx) == before);
    p.invoke_toggle_favorite(id("Zz last"));
    ctx.advance(300);
    check("the list stays when a star moves a contact", star("Zz last") && under(ctx) == before);
    p.invoke_toggle_favorite(id("Zz last"));
    ctx.advance(300);
    check("and when the star goes", !star("Zz last") && under(ctx) == before);
    ctx.shot("many-middle-synced");
    (0..12).for_each(|_| scroll(ctx, -30000.0));
    ctx.shot("many-end");
    (0..12).for_each(|_| scroll(ctx, 30000.0));
    ctx.shot("many-top");

    // "Erase all data" in Settings, then back here
    check("before the erase the lists are full", p.get_contacts().row_count() > 2000 && p.get_recents().row_count() > 0 && ui.global::<Msg>().get_threads().row_count() > 0);
    shell.invoke_close_app();
    ctx.advance(900);
    shell.invoke_open_app("settings".into(), 152.0, 300.0, 56.0);
    ctx.advance(900);
    (0..2).for_each(|_| ui.global::<Settings>().invoke_row_clicked("act:erase".into()));
    check("erased: the messages go at once", ui.global::<Msg>().get_threads().row_count() == 0);
    shell.invoke_close_app();
    ctx.advance(900);
    shell.invoke_open_app("phone".into(), 152.0, 300.0, 56.0);
    ctx.advance(1200);
    // another app was here: this one is made when it is drawn, at its place
    ctx.advance(300);
    check("erased: no contact and no call is listed", p.get_contacts().row_count() == 0 && p.get_recents().row_count() == 0);
    ctx.shot("list-erased");
}

fn main() {
    pictures();
    let wrong = WRONG.load(std::sync::atomic::Ordering::Relaxed);
    if wrong > 0 {
        eprintln!("{wrong} checks failed");
        std::process::exit(1);
    }
}

fn pictures() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "screens".into());
    std::fs::create_dir_all(&out).unwrap();
    for e in std::fs::read_dir(&out).unwrap().flatten() {
        if e.path().extension().map(|x| x == "png").unwrap_or(false) {
            let _ = std::fs::remove_file(e.path());
        }
    }

    let home = std::env::temp_dir().join("cheip-demo-home");
    demo_home(&home);
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CACHE_HOME", home.join(".cache"));
    std::env::set_var("CHEIP_AUDIO_SINK", "fakesink");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless { window: window.clone(), clock: clock.clone() })).unwrap();
    let mut ctx = Ctx { window: window.clone(), clock, out: out.clone(), frames: vec![] };

    let ui = AppWindow::new().unwrap();
    // CHEIP_LANG=it: the screens in another language
    if let Ok(l) = std::env::var("CHEIP_LANG") {
        cheip_shell::i18n::set(&l);
    }
    let splash = std::env::var("CHEIP_SPLASH").is_ok();
    ui.global::<Shell>().set_show_splash(splash);
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    window.set_size(slint::PhysicalSize::new(w_px(), h_px()));

    let now = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap().and_hms_opt(22, 51, 0).unwrap();
    // CHEIP_FIRST: the phone as it starts the very first time (no saved data)
    let first = std::env::var("CHEIP_FIRST").is_ok();
    let store = if first { cheip_shell::store::Store::memory(cheip_shell::store::Data::first_start()) } else { cheip_shell::demo::store() };
    let st = controller::wire(&ui, store, now, false);

    if !first {
        cheip_shell::demo::apply(&ui, &st);
    }
    // CHEIP_REAL: only what works on the Lumia today (no Wi-Fi or modem icons)
    if std::env::var("CHEIP_REAL").is_ok() {
        let sys = ui.global::<cheip_shell::Sys>();
        sys.set_has_wifi(false);
        sys.set_has_cell(false);
        sys.set_wifi_on(false);
    }
    // CHEIP_ANIMCHECK: is anything forcing endless redraws on the idle home (lite, charging)?
    if std::env::var("CHEIP_ANIMCHECK").is_ok() {
        ui.global::<cheip_shell::Theme>().set_lite(true);
        let sys = ui.global::<cheip_shell::Sys>();
        sys.set_charging(true);
        sys.set_has_battery(true);
        sys.set_has_backlight(false);
        if let Ok(b) = std::env::var("CHEIP_BRIGHT") { sys.set_brightness(b.parse().unwrap_or(1.0)); }
        println!("ANIMCHECK brightness={}", sys.get_brightness());
        for _ in 0..3 { ctx.advance(1000); ctx.shot("animcheck"); }
        // One idle second at 60 Hz: how many frames does Slint want to repaint?
        let mut frames = 0;
        for _ in 0..60 {
            ctx.advance(16);
            let mut buf = vec![PremultipliedRgbaColor::default(); (w_px() * h_px()) as usize];
            if window.draw_if_needed(|r| { r.render(&mut buf, w_px() as usize); }) { frames += 1; }
        }
        println!("ANIMCHECK idle repaints per second={frames} active_animations={}", window.has_active_animations());
        // Cost of one full-screen frame (what every animation step pays on the phone)
        let mut buf = vec![PremultipliedRgbaColor::default(); (w_px() * h_px()) as usize];
        let t0 = std::time::Instant::now();
        let n: usize = std::env::var("CHEIP_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
        for _ in 0..n {
            window.request_redraw();
            window.draw_if_needed(|r| { r.render(&mut buf, w_px() as usize); });
        }
        println!("ANIMCHECK full frame {:.1} ms on this PC", t0.elapsed().as_secs_f64() * 1000.0 / n as f64);
        return;
    }
    let shell = ui.global::<Shell>();
    let set = ui.global::<Settings>();
    let open = |id: &str| shell.invoke_open_app(id.into(), 152.0, 300.0, 56.0);

    // CHEIP_ONLY=settings: the Settings pages one by one (CHEIP_PAGES, comma separated)
    if std::env::var("CHEIP_ONLY").map(|v| v == "settings").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        // CHEIP_LANG=it: the pages in another language (longer words)
        if let Ok(l) = std::env::var("CHEIP_LANG") {
            cheip_shell::i18n::set(&l);
        }
        {
            // calendar accounts: one that works, one that does not
            use cheip_shell::{caldav::RemoteCal, store::Account};
            let mut s = st.borrow_mut();
            for (label, user, server, error, cals) in [
                ("Fastmail", "ada@fastmail.com", "https://caldav.fastmail.com/", "", &[("Personal", true), ("Team", false)][..]),
                ("cloud.example.org", "ada", "https://cloud.example.org/", "Wrong username or password", &[("Home", true)][..]),
            ] {
                let last_sync = chrono::Local::now().timestamp();
                let id = s.store.add_account(Account { kind: "caldav".into(), label: label.into(), user: user.into(), server: server.into(), error: error.into(), last_sync, cal: true, ..Default::default() });
                let cals: Vec<RemoteCal> = cals.iter().map(|(n, w)| RemoteCal { href: format!("{server}{n}/"), name: n.to_string(), writable: *w, ..Default::default() }).collect();
                let _ = s.store.set_account_cals(&id, &cals);
            }
            let cal = s.store.data.account_cals[0].id.clone();
            s.store.queue(cheip_shell::store::Pending { cal, href: "https://caldav.fastmail.com/Personal/1.ics".into(), op: "put".into(), ..Default::default() });
        }
        let t0 = std::time::Instant::now();
        open("settings");
        ctx.advance(16);
        println!("SETTINGS opened in {:.0} ms on this PC", t0.elapsed().as_secs_f64() * 1000.0);
        ctx.advance(700);
        ctx.shot("settings");
        // half way into a page: it slides over the list
        set.invoke_open_page("sound".into());
        ctx.advance(120);
        ctx.shot("settings-sliding");
        ctx.advance(600);
        for p in std::env::var("CHEIP_PAGES").unwrap_or_else(|_| "network,wifi,devices,apps,apps_all,notifications,battery,storage,sound,display,nightlight,style,a11y,security,lockscreen,accounts,location,android,system,gestures,keyboard,datetime,update,reset,developer,about".into()).split(',') {
            set.invoke_open_page(p.into());
            ctx.advance(500);
            ctx.shot(&format!("settings-{p}"));
            if p == "accounts" {
                account_shots(&mut ctx, &ui);
                account_part_shots(&mut ctx, &ui, &st);
            }
        }
        return;
    }

    // CHEIP_ONLY=contacts: a contact with several numbers in the list, its
    // sheet, its form (with a number added) and the Messages picker
    if std::env::var("CHEIP_ONLY").map(|v| v == "contacts").unwrap_or(false) {
        let tap = |x: f32, y: f32| {
            let p = slint::LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerPressed { position: p, button: slint::platform::PointerEventButton::Left });
            window.dispatch_event(WindowEvent::PointerReleased { position: p, button: slint::platform::PointerEventButton::Left });
        };
        let (w, h) = (w_px() as f32 / 2.0, h_px() as f32 / 2.0);
        let land = w > h;
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        open("phone");
        ctx.advance(900);
        ui.global::<Phone>().set_tab(2);
        ctx.advance(400);
        ctx.shot("contacts-list");
        // Marco, the favorite: the first row, with two numbers
        let (cx, top) = if land { (88.0, 72.0) } else { (0.0, 96.0) };
        tap(cx + (w - cx) / 2.0, top + 80.0);
        ctx.advance(800);
        ctx.shot("contacts-sheet");
        // Edit: the fourth of the sheet's five actions
        let sheet_h = (380.0f32 + 2.0 * 64.0 + 8.0).min(h - 40.0);
        tap(12.0 + (w - 24.0) * 7.0 / 10.0, h - sheet_h + 194.0 + 24.0);
        ctx.advance(800);
        ctx.shot("contacts-edit");
        ui.global::<Phone>().invoke_form_add();
        ctx.advance(400);
        ctx.shot("contacts-edit-added");
        shell.invoke_close_app();
        ctx.advance(800);
        open("messages");
        ctx.advance(900);
        ui.global::<Msg>().invoke_pick_search("mar".into());
        tap(w - 60.0, h - 60.0);
        ctx.advance(800);
        ctx.shot("contacts-message-pick");
        return;
    }
    // CHEIP_ONLY=phone: the contacts of an account in the Phone app
    if std::env::var("CHEIP_ONLY").map(|v| v == "phone").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        open("phone");
        ctx.advance(900);
        ui.global::<Phone>().set_tab(2);
        ctx.advance(1200);
        phone_account_shots(&mut ctx, &ui, &st);
        return;
    }
    // CHEIP_ONLY=vcf: Contacts > menu, a .vcf imported (the toast), the
    // same file opened in Files, and a .vcf attachment in Mail
    if std::env::var("CHEIP_ONLY").map(|v| v == "vcf").unwrap_or(false) {
        let tap = |x: f32, y: f32| {
            let p = slint::LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerPressed { position: p, button: slint::platform::PointerEventButton::Left });
            window.dispatch_event(WindowEvent::PointerReleased { position: p, button: slint::platform::PointerEventButton::Left });
        };
        let (w, h) = (w_px() as f32 / 2.0, h_px() as f32 / 2.0);
        let land = w > h;
        let file = "BEGIN:VCARD\r\nVERSION:2.1\r\nN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:Ni=C3=B1o;Jos=C3=A9;;;\r\nTEL;CELL:+34 600 111 222\r\nTEL;HOME:+34 91 234 5678\r\nEND:VCARD\r\n\
                    BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Giulia Bianchi\r\nTEL;TYPE=CELL:+39 340 555 0101\r\nTEL;TYPE=WORK:+39 02 555 0102\r\nEND:VCARD\r\n\
                    BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Zoë Laurent\r\nTEL;VALUE=uri;TYPE=cell:tel:+33 6 12 34 56 78\r\nEND:VCARD\r\n";
        let list = cheip_shell::vcard::parse(file);
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        open("phone");
        ctx.advance(900);
        ui.global::<Phone>().set_tab(2);
        ctx.advance(400);
        // the menu button, left of the gear
        tap(w - 108.0 + 22.0, if land { 26.0 } else { 38.0 } + 22.0);
        ctx.advance(800);
        ctx.shot("vcf-menu");
        // what Import from file does once a file is picked
        tap(w / 2.0, 40.0);
        ctx.advance(600);
        cheip_shell::ctl_comm::import_contacts(list.clone());
        ctx.advance(500);
        ctx.shot("vcf-imported");
        // the toast goes before the next screen
        ctx.advance(3200);
        shell.invoke_close_app();
        ctx.advance(800);
        open("files");
        ctx.advance(900);
        let f = ui.global::<Files>();
        f.set_viewer_title("Contacts.vcf".into());
        f.set_viewer_pos("".into());
        f.set_viewer_text(cheip_shell::ctl_comm::vcf_summary(&list).into());
        f.set_viewer_vcf(true);
        f.set_viewer("text".into());
        ctx.advance(600);
        ctx.shot("vcf-files");
        f.set_viewer("".into());
        f.set_viewer_vcf(false);
        shell.invoke_close_app();
        ctx.advance(800);
        open("mail");
        ctx.advance(900);
        cheip_shell::ctl_mail::preview(&ui);
        cheip_shell::ctl_mail::preview_read(&ui);
        let g = ui.global::<cheip_shell::MailG>();
        g.set_r_atts(slint::ModelRc::new(slint::VecModel::from(vec![
            cheip_shell::MailAtt { name: "Giulia Bianchi.vcf".into(), size: "1 KB".into(), vcf: true },
            cheip_shell::MailAtt { name: "map-pins.png".into(), size: "412 KB".into(), vcf: false },
        ])));
        ctx.advance(900);
        ctx.shot("vcf-mail");
        return;
    }
    // CHEIP_ONLY=detoxpick: the Detox app list dragged to its end
    if std::env::var("CHEIP_ONLY").map(|v| v == "detoxpick").unwrap_or(false) {
        use slint::platform::{PointerEventButton, WindowEvent};
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        open("detox");
        ctx.advance(1200);
        let d = ui.global::<cheip_shell::DetoxG>();
        d.set_picking(true);
        ctx.advance(900);
        ctx.shot("detoxpick-top");
        let sz = ui.window().size().to_logical(ui.window().scale_factor());
        let (x, y0) = (sz.width / 2.0, sz.height * 0.62);
        for n in 0..8 {
            ui.window().dispatch_event(WindowEvent::PointerPressed { position: slint::LogicalPosition::new(x, y0), button: PointerEventButton::Left });
            for k in 1..=10 {
                ctx.advance(16);
                ui.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y0 - k as f32 * 16.0) });
            }
            ctx.advance(16);
            ui.window().dispatch_event(WindowEvent::PointerReleased { position: slint::LogicalPosition::new(x, y0 - 160.0), button: PointerEventButton::Left });
            ctx.advance(900);
            if n == 1 { ctx.shot("detoxpick-mid"); }
        }
        ctx.advance(1500);
        ctx.shot("detoxpick-end");
        return;
    }
    // CHEIP_ONLY=share: the share menu over the browser
    if std::env::var("CHEIP_ONLY").map(|v| v == "share").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        ui.global::<cheip_shell::ShareG>().invoke_share("Cheip OS".into(), "https://github.com/cheipstudio-cmyk/cheip-os".into());
        ctx.advance(800);
        ctx.shot("share");
        return;
    }
    // CHEIP_ONLY=browser: the browser's own bars over the sample page
    if std::env::var("CHEIP_ONLY").map(|v| v == "browser").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        let t = |title: &str, host: &str| cheip_shell::WebTab { title: title.into(), url: format!("https://{host}/").into(), host: host.into() };
        let w = ui.global::<cheip_shell::WebG>();
        w.set_tabs(slint::ModelRc::new(slint::VecModel::from(vec![t("Cheip OS", "cheipos.org"), t("Wikipedia, the free encyclopedia", "en.wikipedia.org"), t("DuckDuckGo", "duckduckgo.com")])));
        w.set_cur(0);
        w.set_url("https://cheipos.org/".into());
        w.set_host("cheipos.org".into());
        w.set_title("Cheip OS".into());
        open("browser");
        ctx.advance(1200);
        ctx.shot("browser-bars");
        return;
    }
    // CHEIP_ONLY=calendar: calendars added by their link, a linked event,
    // the Other calendars sheet and the question for an .ics file
    if std::env::var("CHEIP_ONLY").map(|v| v == "calendar").unwrap_or(false) {
        let tap = |x: f32, y: f32| {
            let p = slint::LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerPressed { position: p, button: slint::platform::PointerEventButton::Left });
            window.dispatch_event(WindowEvent::PointerReleased { position: p, button: slint::platform::PointerEventButton::Left });
        };
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        {
            let ics = concat!(
                "BEGIN:VCALENDAR\r\nX-WR-CALNAME:Public holidays\r\n",
                "BEGIN:VEVENT\r\nUID:h1\r\nDTSTART;VALUE=DATE:20261225\r\nDTEND;VALUE=DATE:20261226\r\nSUMMARY:Christmas Day\r\nEND:VEVENT\r\n",
                "BEGIN:VEVENT\r\nUID:h2\r\nDTSTART;VALUE=DATE:20261226\r\nDTEND;VALUE=DATE:20261227\r\nSUMMARY:Boxing Day\r\nEND:VEVENT\r\n",
                "BEGIN:VEVENT\r\nUID:h3\r\nDTSTART;VALUE=DATE:20270101\r\nDTEND;VALUE=DATE:20270102\r\nSUMMARY:New Year's Day\r\nEND:VEVENT\r\n",
                "END:VCALENDAR\r\n"
            );
            let games = concat!(
                "BEGIN:VCALENDAR\r\n",
                "BEGIN:VEVENT\r\nUID:g1\r\nDTSTART;TZID=Europe/Rome:20261125T200000\r\nDTEND;TZID=Europe/Rome:20261125T214500\r\nRRULE:FREQ=WEEKLY;COUNT=6\r\nSUMMARY:Lions v Eagles\r\nLOCATION:Riverside Ground\r\nEND:VEVENT\r\n",
                "END:VCALENDAR\r\n"
            );
            let (from, to) = (NaiveDate::from_ymd_opt(2026, 9, 1).unwrap(), NaiveDate::from_ymd_opt(2027, 12, 31).unwrap());
            let mut s = st.borrow_mut();
            let t = now.and_utc().timestamp() - 600;
            for (name, host, text, error) in [("Public holidays", "calendar.google.com", ics, ""), ("Lions fixtures", "fixtures.example.org", games, ""), ("Team rota", "cloud.example.org", "", "Could not reach the site")] {
                let id = s.store.add_link(name, host);
                s.store.set_link_events(&id, &cheip_shell::ics::parse(text, from, to).events);
                if let Some(l) = s.store.data.cal_links.iter_mut().find(|l| l.id == id) {
                    l.updated = if error.is_empty() { t } else { 0 };
                    l.error = error.into();
                }
            }
        }
        open("calendar");
        ui.global::<Cal>().invoke_today();
        ctx.advance(1200);
        ctx.shot("calendar-linked");
        // the linked match, read only: the card after Groceries
        let n = 2usize;
        let sz = ui.window().size().to_logical(ui.window().scale_factor());
        if sz.width > sz.height {
            tap(sz.width * 0.55 + 100.0, 76.0 + 50.0 + 36.0 + (n.saturating_sub(1)) as f32 * 80.0);
        } else {
            let rows = ui.global::<Cal>().get_cells().iter().map(|c| c.row).max().unwrap_or(4) + 1;
            tap(180.0, 124.0 + rows as f32 * 46.0 + 10.0 + 50.0 + 36.0 + (n.saturating_sub(1)) as f32 * 80.0);
        }
        ctx.advance(700);
        ctx.shot("calendar-linked-event");
        tap(sz.width / 2.0, 30.0);
        ctx.advance(600);
        ui.global::<Cal>().invoke_next_month();
        ui.global::<Cal>().invoke_select(25);
        ctx.advance(600);
        ctx.shot("calendar-holiday");
        ui.global::<Cal>().invoke_open_links();
        ctx.advance(800);
        ctx.shot("calendar-other-calendars");
        ui.global::<Cal>().set_links_open(false);
        ctx.advance(600);
        let c = ui.global::<Cal>();
        c.set_import_name("Conference 2027.ics".into());
        c.set_import_count(6);
        c.set_import_text("Registration  ·  Tue 9 Feb, 08:30\nOpening talk  ·  Tue 9 Feb, 10:00\nWorkshops  ·  Tue 9 Feb, 14:00\nDinner  ·  Tue 9 Feb, 19:30\nand 2 more".into());
        c.set_import_open(true);
        ctx.advance(800);
        ctx.shot("calendar-import");
        calendar_account_shots(&mut ctx, &ui, &st);
        return;
    }
    // CHEIP_ONLY=camera: the camera with a sample picture, three lenses
    if std::env::var("CHEIP_ONLY").map(|v| v == "camera").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        let c = ui.global::<cheip_shell::Cam>();
        let (w, h) = (300u32, 400u32);
        let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
        for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
            let (x, y) = ((i as u32 % w) as f32 / w as f32, (i as u32 / w) as f32 / h as f32);
            *px = slint::Rgba8Pixel { r: (40.0 + 120.0 * y) as u8, g: (90.0 + 90.0 * (1.0 - y) + 30.0 * x) as u8, b: (150.0 - 60.0 * y) as u8, a: 255 };
        }
        c.set_frame(slint::Image::from_rgba8(buf.clone()));
        c.set_last(slint::Image::from_rgba8(buf));
        c.set_has_last(true);
        c.set_available(true);
        c.set_live(true);
        c.set_message("".into());
        c.set_has_flash(true);
        c.set_can_flip(true);
        c.set_lenses(slint::ModelRc::new(slint::VecModel::from(vec!["0.5×".into(), "1×".into(), "2×".into()])));
        c.set_lens_cur(1);
        open("camera");
        ctx.advance(1200);
        ctx.shot("camera-photo");
        c.set_level(true);
        c.set_roll(4.0);
        c.set_roll_ok(true);
        ctx.advance(500);
        ctx.shot("camera-level");
        c.set_level(false);
        c.set_aspect(1);
        c.set_grid(true);
        c.set_timer(3);
        c.set_counting(2);
        ctx.advance(600);
        ctx.shot("camera-wide-timer");
        c.set_counting(0);
        c.set_mode(1);
        c.set_recording(true);
        c.set_rec_time("0:12".into());
        ctx.advance(600);
        ctx.shot("camera-recording");
        return;
    }
    // CHEIP_ONLY=novagram: the Telegram client with sample chats
    if std::env::var("CHEIP_ONLY").map(|v| v == "novagram").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        if let Ok(mut on) = cheip_shell::controller::OPTIONAL_ON.lock() {
            on.push("novagram".into());
        }
        open("novagram");
        ctx.advance(900);
        ctx.shot("novagram-login");
        cheip_shell::ctl_novagram::preview(&ui);
        ctx.advance(900);
        ctx.shot("novagram");
        ui.global::<cheip_shell::Nova>().set_chatting(true);
        std::env::set_var("NOVA_DEMO", "chat");
        cheip_shell::ctl_novagram::preview(&ui);
        ctx.advance(900);
        ctx.shot("novagram-chat");
        {
            let n = ui.global::<cheip_shell::Nova>();
            n.set_call_who("Tom".into());
            n.set_call_initial("T".into());
            n.set_call_hue(3);
            n.set_call_incoming(true);
            n.set_call_state(0);
            n.set_call_on(true);
        }
        ctx.advance(600);
        ctx.shot("novagram-call-in");
        {
            let n = ui.global::<cheip_shell::Nova>();
            n.set_call_state(4);
            n.set_call_time("2:41".into());
        }
        ctx.advance(600);
        ctx.shot("novagram-call");
        ui.global::<cheip_shell::Nova>().set_call_on(false);
        return;
    }
    // CHEIP_ONLY=code: the editor on a small project, the files, the
    // problems, the assistant and the terminal
    if std::env::var("CHEIP_ONLY").map(|v| v == "code").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        if let Ok(mut on) = cheip_shell::controller::OPTIONAL_ON.lock() {
            on.push("code".into());
        }
        open("code");
        ctx.advance(900);
        for m in ["", "files", "problems", "ai", "term"] {
            cheip_shell::ctl_code::preview(&ui, m);
            ctx.advance(900);
            ctx.shot(if m.is_empty() { "code".to_string() } else { format!("code-{m}") }.as_str());
        }
        return;
    }
    // CHEIP_ONLY=remote: the TV remote (phones with an infrared blaster):
    // the keys, the brand list and the guided "Find my TV"
    if std::env::var("CHEIP_ONLY").map(|v| v == "remote").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        if let Ok(mut on) = cheip_shell::controller::OPTIONAL_ON.lock() {
            on.push("remote".into());
        }
        let r = ui.global::<cheip_shell::Remote>();
        let brands: Vec<slint::SharedString> = ["Samsung", "LG", "Sony", "Philips", "Panasonic", "TCL", "Hisense", "Sharp", "Toshiba", "Grundig"].iter().map(|b| (*b).into()).collect();
        r.set_brands(slint::ModelRc::new(slint::VecModel::from(brands)));
        r.set_brand(0);
        r.set_brand_name("Samsung".into());
        open("remote");
        ctx.advance(1200);
        ctx.shot("remote");
        r.set_picking(true);
        ctx.advance(800);
        ctx.shot("remote-brands");
        r.set_picking(false);
        r.set_finding(true);
        r.set_find_phase(0);
        ctx.advance(800);
        ctx.shot("remote-find-brand");
        r.set_find_phase(1);
        r.set_find_step(0);
        r.set_find_index(3);
        r.set_find_total(42);
        ctx.advance(800);
        ctx.shot("remote-find-power");
        r.set_find_step(1);
        r.set_find_worked("Power".into());
        ctx.advance(800);
        ctx.shot("remote-find-volume");
        r.set_find_phase(2);
        r.set_find_worked("Power, Volume +, Volume -, Mute".into());
        ctx.advance(800);
        ctx.shot("remote-find-name");
        return;
    }
    // CHEIP_ONLY=maps: the map, a search, a way and the guidance (tiles
    // from the network when there is one, the plain ground otherwise)
    if std::env::var("CHEIP_ONLY").map(|v| v == "maps").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        if let Ok(mut on) = cheip_shell::controller::OPTIONAL_ON.lock() {
            on.push("maps".into());
        }
        // tiles kept from the network beforehand (CHEIP_MAP_CACHE=folder), so
        // the pictures show a real map without going online
        if let (Ok(src), Ok(home)) = (std::env::var("CHEIP_MAP_CACHE"), std::env::var("HOME")) {
            let dst = std::path::Path::new(&home).join(".cache");
            let _ = std::fs::create_dir_all(&dst);
            let _ = std::process::Command::new("cp").arg("-r").arg(&src).arg(&dst).status();
        }
        open("maps");
        ctx.advance(3000);
        cheip_shell::ctl_maps::preview(&ui, "");
        ctx.advance(6000);
        ctx.shot("maps");
        for m in ["search", "route", "nav"] {
            cheip_shell::ctl_maps::preview(&ui, m);
            ctx.advance(4000);
            ctx.shot(&format!("maps-{m}"));
        }
        return;
    }
    // CHEIP_ONLY=mail: just the Mail app (setup, list, folders, reading, writing)
    if std::env::var("CHEIP_ONLY").map(|v| v == "mail").unwrap_or(false) {
        ctx.advance(1500);
        shell.invoke_unlock();
        ctx.advance(800);
        open("mail");
        ctx.advance(900);
        ui.global::<cheip_shell::MailG>().invoke_email_typed("eugenio@gmail.com".into());
        ctx.advance(300);
        ctx.shot("mail-setup");
        cheip_shell::ctl_mail::preview(&ui);
        ctx.advance(900);
        ctx.shot("mail");
        ui.global::<cheip_shell::MailG>().set_drawer(true);
        ctx.advance(700);
        ctx.shot("mail-folders");
        ui.global::<cheip_shell::MailG>().set_drawer(false);
        ctx.advance(500);
        cheip_shell::ctl_mail::preview_read(&ui);
        ctx.advance(160);
        ctx.shot("mail-opening");
        ctx.advance(700);
        ctx.shot("mail-read");
        ui.global::<cheip_shell::MailG>().invoke_compose();
        ctx.advance(160);
        ctx.shot("mail-compose-in");
        ctx.advance(700);
        ctx.shot("mail-compose");
        let g = ui.global::<cheip_shell::MailG>();
        g.set_composing(false);
        g.set_reading(false);
        ctx.advance(500);
        g.set_moving(true);
        g.set_drawer(true);
        ctx.advance(700);
        ctx.shot("mail-move");
        g.set_drawer(false);
        g.set_moving(false);
        g.set_searching(true);
        ctx.advance(600);
        ctx.shot("mail-search");
        return;
    }
    // CHEIP_FIRST: first start home, its edit state, the big clock's
    // Customize sheet, the widget picker, small widgets with the big one,
    // a widget held and dragged, and the calendar's new event sheet
    if first {
        let press = |x: f32, y: f32| window.dispatch_event(WindowEvent::PointerPressed { position: slint::LogicalPosition::new(x, y), button: slint::platform::PointerEventButton::Left });
        let mv = |x: f32, y: f32| window.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x, y) });
        let release = |x: f32, y: f32| window.dispatch_event(WindowEvent::PointerReleased { position: slint::LogicalPosition::new(x, y), button: slint::platform::PointerEventButton::Left });
        let sys = ui.global::<cheip_shell::Sys>();
        ui.global::<Weather>().set_temp("8°".into());
        ui.global::<Weather>().set_place("Sesto Calende".into());
        ui.global::<Weather>().set_desc("Mostly sunny".into());
        shell.invoke_unlock();
        ctx.advance(1500);
        ctx.shot("first-home");
        // hold the big clock: edit mode with its remove and edit buttons
        // the middle of the big clock, whatever the screen size
        let (hx, hy) = (w_px() as f32 / 4.0, 48.0 + (h_px() as f32 / 2.0 - 160.0) * 0.3);
        press(hx, hy);
        ctx.advance(600);
        release(hx, hy);
        ctx.advance(700);
        ctx.shot("first-hold-hero");
        sys.set_hero_sheet(true);
        ctx.advance(700);
        ctx.shot("hero-customize");
        sys.set_hero_alpha(0.15);
        sys.set_hero_tone(2);
        ctx.advance(500);
        ctx.shot("hero-customize-glass");
        sys.set_hero_alpha(0.94);
        sys.set_hero_tone(0);
        sys.set_hero_sheet(false);
        ctx.advance(600);
        shell.set_widget_picker(true);
        ctx.advance(800);
        ctx.shot("widget-picker");
        press(180.0, 560.0);
        for k in 1..=12 { ctx.advance(16); mv(180.0, 560.0 - k as f32 * 30.0); }
        release(180.0, 200.0);
        ctx.advance(1200);
        ctx.shot("widget-picker-scrolled");
        // drag the sheet down by its header: it follows the finger
        press(180.0, 100.0);
        for k in 1..=6 { ctx.advance(16); mv(180.0, 100.0 + k as f32 * 20.0); }
        ctx.advance(16);
        ctx.shot("widget-picker-dragging");
        release(180.0, 220.0);
        ctx.advance(800);
        shell.set_widget_picker(false);
        shell.invoke_widget_add("weather".into());
        shell.invoke_widget_add("bat".into());
        shell.set_edit_mode(false);
        ctx.advance(900);
        ctx.shot("home-hero-and-widgets");
        // hold the second small widget and drag it onto the first
        let (sw, sh) = (w_px() as f32 / 2.0, h_px() as f32 / 2.0);
        let wy = 48.0 + 2.0 * ((sh - 108.0 - 48.0 - 8.0) / 4.0) + 50.0;
        let _ = sw;
        press(270.0 * sw / 360.0, wy);
        ctx.advance(600);
        for k in 1..=8 { ctx.advance(16); mv(270.0 - k as f32 * 20.0, wy + 4.0); }
        ctx.advance(200);
        ctx.shot("widget-drag");
        release(110.0, wy + 4.0);
        ctx.advance(800);
        shell.set_edit_mode(false);
        ctx.advance(500);
        // edit mode with 4, 3 and 2 columns: no badge or label over another
        sys.invoke_hero_set(false);
        for c in [4, 3, 2] {
            ui.global::<Style>().set_grid_cols(c);
            shell.set_edit_mode(true);
            ctx.advance(900);
            ctx.shot(&format!("edit-cols-{c}"));
        }
        ui.global::<Style>().set_grid_cols(4);
        sys.invoke_hero_set(true);
        shell.set_edit_mode(false);
        ctx.advance(600);
        open("calendar");
        ctx.advance(900);
        let (w, h) = (w_px() as f32 / 2.0, h_px() as f32 / 2.0);
        press(w - 56.0, h - 56.0);
        release(w - 56.0, h - 56.0);
        release(304.0, 584.0);
        ctx.advance(700);
        ctx.shot("calendar-new-event");
        return;
    }

    // CHEIP_DETOX: the Detox app, every clock style on the Detox home, night
    // CHEIP_SIM: the SIM PIN screen, then the PUK one
    if std::env::var("CHEIP_SIM").is_ok() {
        shell.invoke_unlock();
        ctx.advance(600);
        let g = ui.global::<cheip_shell::SimG>();
        g.set_retries(3);
        g.set_shown(true);
        ctx.advance(600);
        ctx.shot("sim-pin");
        g.set_wrong(true);
        g.set_retries(2);
        ctx.advance(300);
        ctx.shot("sim-wrong");
        g.set_wrong(false);
        g.set_puk(true);
        g.set_retries(10);
        ctx.advance(300);
        ctx.shot("sim-puk");
        return;
    }
    if std::env::var("CHEIP_DETOX").is_ok() {
        shell.invoke_unlock();
        ctx.advance(1200);
        let d = ui.global::<DetoxG>();
        let it = |id: &str, name: &str, g: slint::SharedString, on: bool| DetoxItem { id: id.into(), name: name.into(), glyph: g, on };
        let ic = ui.global::<Icons>();
        let all = vec![
            it("phone", "Phone", ic.get_phone_f(), true),
            it("messages", "Messages", ic.get_message_f(), true),
            it("camera", "Camera", ic.get_camera_f(), false),
            it("org.videolan.vlc", "VLC", ic.get_music_f(), true),
            it("notes", "Notes", ic.get_notes_f(), false),
            it("browser", "Browser", ic.get_globe_f(), false),
        ];
        let fixed: Vec<DetoxItem> = all[..2].to_vec();
        let all: Vec<DetoxItem> = all[2..].to_vec();
        let chosen: Vec<DetoxItem> = all.iter().filter(|a| a.on).cloned().collect();
        d.set_fixed(slint::ModelRc::new(slint::VecModel::from(fixed)));
        d.set_apps(slint::ModelRc::new(slint::VecModel::from(all)));
        d.set_chosen(slint::ModelRc::new(slint::VecModel::from(chosen)));
        d.set_words_a("twenty five past".into());
        d.set_words_b("ten".into());
        d.set_since("Detox for 1 h 20 min".into());
        d.set_style(0);
        open("detox");
        ctx.advance(1200);
        ctx.shot("detox-app");
        d.set_picking(true);
        ctx.advance(700);
        ctx.shot("detox-pick");
        d.set_picking(false);
        ctx.advance(500);
        shell.invoke_close_app();
        ctx.advance(900);
        d.set_active(true);
        d.set_intro(true);
        ctx.advance(16);
        ctx.shot("detox-intro-start");
        ctx.advance(450);
        ctx.shot("detox-intro");
        ctx.advance(500);
        ctx.shot("detox-intro-late");
        ctx.advance(2000);
        for i in 0..12 {
            d.set_style(i);
            d.set_color(if i >= 8 { (i - 6) as i32 } else { 0 });
            ctx.advance(500);
            ctx.shot(&format!("detox-home-{i}"));
        }
        ctx.shot("detox-home-nohint");
        d.set_style(8);
        d.set_color(5);
        d.set_night(true);
        d.set_drift_x(0.2);
        d.set_drift_y(0.65);
        ctx.advance(5000);
        ctx.shot("detox-night");
        d.set_landscape(true);
        d.set_style(0);
        ctx.advance(5000);
        ctx.shot("detox-bedside");
        return;
    }
    // CHEIP_PREVIEW: the screens added lately (Store, new contact with country
    // code, new message with contacts, keyboard edit bar)
    if std::env::var("CHEIP_PREVIEW").is_ok() {
        let tap = |x: f32, y: f32| {
            let p = slint::LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerPressed { position: p, button: slint::platform::PointerEventButton::Left });
            window.dispatch_event(WindowEvent::PointerReleased { position: p, button: slint::platform::PointerEventButton::Left });
        };
        ui.global::<Style>().invoke_set_wallpaper(1);
        ctx.advance(500);
        ui.global::<Sys>().set_w_show(true);
        ui.global::<Sys>().set_w_ram(true);
        ui.global::<Sys>().set_w_bat(true);
        shell.invoke_widget_add("weather".into());
        shell.invoke_widget_add("music".into());
        ui.global::<Weather>().set_temp("8°".into());
        ui.global::<Weather>().set_place("Sesto Calende".into());
        ui.global::<Weather>().set_desc("Mostly sunny".into());
        ui.global::<Style>().set_labels(false);
        // lock screen: notification icons, one opened, the player
        {
            let au = ui.global::<cheip_shell::Audio>();
            au.set_active(true); au.set_playing(true); au.set_title("Midnight Synthwave".into()); au.set_sub("Kiasmos · Aether Sessions".into()); au.set_progress(0.62);
        }
        ctx.advance(600);
        ctx.shot("lock-icons");
        tap(156.0, 640.0 - 172.0);
        ctx.advance(500);
        ctx.shot("lock-peek");
        ui.global::<Sys>().set_lock_type(1);
        tap(180.0, 640.0 - 96.0);
        ctx.advance(500);
        ctx.shot("lock-pin");
        ui.global::<Sys>().set_lock_type(2);
        ctx.advance(400);
        ctx.shot("lock-pattern");
        ui.global::<Sys>().set_lock_type(0);
        tap(180.0, 640.0 - 110.0 + 24.0); // Cancel closes the pad
        ctx.advance(400);
        shell.set_controls_open(true);
        ctx.advance(700);
        ctx.shot("shade-player");
        shell.set_controls_open(false);
        ctx.advance(500);
        shell.invoke_unlock();
        ctx.advance(1500);
        ctx.shot("home-widgets");
        open("messages");
        ctx.advance(900);
        shell.invoke_close_app();
        ctx.advance(1500);
        ctx.shot("home-running");
        ui.global::<Style>().set_labels(true);
        ctx.advance(600);
        ctx.shot("home-labels");
        shell.set_edit_mode(true);
        ctx.advance(900);
        ctx.shot("home-edit");
        shell.set_widget_picker(true);
        ctx.advance(900);
        ctx.shot("home-widget-picker");
        shell.set_widget_picker(false);
        shell.set_edit_mode(false);
        ctx.advance(600);
        {
            use slint::Model;
            let ids: Vec<String> = shell.get_dock().iter().map(|a| a.id.to_string()).collect();
            let n = ids.len();
            for (k, id) in ids.iter().enumerate() {
                shell.invoke_unpin(id.into());
                ctx.advance(900);
                ctx.shot(&format!("home-dock-{}", n - k - 1));
            }
            for id in ids.iter() {
                shell.invoke_pin(id.into());
            }
            ctx.advance(600);
        }
        ctx.advance(600);
        open("settings");
        ctx.advance(900);
        set.invoke_open_page("lockscreen".into());
        ctx.advance(700);
        ctx.shot("settings-lockscreen");
        set.set_lock_setup(1);
        set.set_lock_setup_open(true);
        ctx.advance(600);
        ctx.shot("settings-lock-setpin");
        set.set_lock_setup_open(false);
        ctx.advance(300);
        set.invoke_open_page("display".into());
        ctx.advance(700);
        ctx.shot("settings-display");
        {
            let y = ui.global::<Sys>();
            y.set_battery(64); y.set_has_battery(true); y.set_charging(false); y.set_eco_on(true);
            y.set_bat_time("About 9 h 40 min left".into());
            y.set_bat_current("Using 182 mA".into());
            y.set_bat_health("Not reported by this battery".into());
            y.set_bat_cycles("3.4 since Cheip OS was installed".into());
            y.set_saver_auto(15); y.set_low_warn(15);
            y.set_cpu_clock("787 MHz now, top 787 MHz".into());
            y.set_gpu_clock("200 MHz now, top 320 MHz".into());
            y.set_cores("2 of 4 on".into());
            y.set_mem_used(352); y.set_mem_total(737); y.set_swap_used(146); y.set_swap_total(1105);
        }
        set.invoke_open_page("nightlight".into());
        ctx.advance(300);
        set.invoke_row_toggled("p:nightlight".into(), true);
        ctx.advance(600);
        eprintln!("night-alpha after switch: {}", ui.global::<Sys>().get_night_alpha());
        ctx.shot("settings-nightlight-on");
        ui.global::<Shell>().set_controls_open(true);
        ctx.advance(600);
        ui.global::<Sys>().set_qs_edit(true);
        ctx.advance(400);
        ctx.shot("qs-edit");
        ui.global::<Sys>().invoke_qs_remove("torcia".into());
        ctx.advance(400);
        ctx.shot("qs-edit-removed");
        ui.global::<Sys>().invoke_qs_reset();
        ui.global::<Sys>().set_qs_edit(false);
        ui.global::<Shell>().set_controls_open(false);
        ctx.advance(600);
        set.invoke_row_toggled("p:nightlight".into(), false);
        ctx.advance(300);
        set.invoke_open_page("lockscreen".into());
        ctx.advance(300);
        set.invoke_row_clicked("opt:lock_left".into());
        ctx.advance(500);
        ctx.shot("settings-choice-sheet");
        set.set_choice_open(false);
        ctx.advance(400);
        set.invoke_open_page("battery".into());
        ctx.advance(700);
        ctx.shot("settings-battery");
        set.invoke_open_page("system".into());
        ctx.advance(700);
        ctx.shot("settings-system");
        ui.global::<Sys>().set_mem_used(352);
        set.invoke_open_page("style".into());
        ctx.advance(700);
        ctx.shot("settings-style");
        ui.global::<Sys>().set_android_ready(false);
        ui.global::<Sys>().set_android_state("Not set up yet. Set up downloads Android for the apps, about 600 MB over Wi-Fi".into());
        set.invoke_open_page("android".into());
        ctx.advance(700);
        ctx.shot("settings-android");
        ui.global::<Sys>().set_android_state("Downloading Android: 212 of 598 MB".into());
        ui.global::<Sys>().set_android_phase("download".into());
        ui.global::<Sys>().set_android_progress(212.0 / 598.0);
        ctx.advance(300);
        ctx.shot("settings-android-download");
        shell.invoke_close_app();
        ctx.advance(800);
        cheip_shell::ctl_store::push(&ui);
        let g = ui.global::<StoreG>();
        let mk = |id: &str, name: &str, sum: &str, action: &str, busy: bool, p: f32| StoreItem {
            id: id.into(), glyph: "".into(), name: name.into(), summary: sum.into(),
            category: (match id { "com.aurora.store" => "Stores", "org.schabi.newpipe" | "org.videolan.vlc" => "Video", "app.organicmaps" => "Maps", "org.telegram.messenger" => "Chat", _ => "Podcasts" }).into(),
            version: "".into(), size: "18 MB".into(),
            icon: slint::Image::default(), has_icon: false, action: action.into(), busy, progress: p, fixed: false,
        };
        g.set_apps(slint::ModelRc::new(slint::VecModel::from(vec![
            mk("com.aurora.store", "Aurora Store", "Apps from Google Play, without a Google account", "Install", false, 0.0),
            mk("org.schabi.newpipe", "NewPipe", "Lightweight YouTube frontend", "Downloading 12 MB of 18 MB", true, 0.66),
            mk("org.videolan.vlc", "VLC", "Plays every video and music file", "Open", false, 0.0),
            mk("app.organicmaps", "Organic Maps", "Offline maps for travellers", "Install", false, 0.0),
            mk("org.telegram.messenger", "Telegram FOSS", "Fast and secure messaging", "Install", false, 0.0),
            mk("de.danoeh.antennapod", "AntennaPod", "Podcast player", "Install", false, 0.0),
        ])));
        let ups = vec![
            mk("org.videolan.vlc", "VLC", "Plays every video and music file", "Update", false, 0.0),
            mk("org.schabi.newpipe", "NewPipe", "Lightweight YouTube frontend", "Updating…", true, 0.9),
            mk("app.organicmaps", "Organic Maps", "Offline maps for travellers", "Waiting…", true, 0.0),
        ];
        g.set_updates(slint::ModelRc::new(slint::VecModel::from(ups)));
        open("store");
        ctx.advance(900);
        ctx.shot("store-apps");
        g.set_updates_open(true);
        ctx.advance(900);
        ctx.shot("store-updates");
        g.set_updates(slint::ModelRc::new(slint::VecModel::from(Vec::<StoreItem>::new())));
        ctx.advance(300);
        ctx.shot("store-updates-none");
        g.set_updates_open(false);
        ctx.advance(600);
        // search
        g.set_query("v".into());
        g.set_results(slint::ModelRc::new(slint::VecModel::from(vec![
            mk("org.videolan.vlc", "VLC", "Plays every video and music file", "Open", false, 0.0),
            mk("app.organicmaps", "Organic Maps", "Offline maps for travellers", "Install", false, 0.0),
        ])));
        ctx.advance(400);
        ctx.shot("store-search");
        g.set_query("zzz".into());
        g.set_results(slint::ModelRc::new(slint::VecModel::from(Vec::<StoreItem>::new())));
        ctx.advance(300);
        ctx.shot("store-search-empty");
        g.set_query("".into());
        // the app page, with three sample screenshots
        let shot_img = |hue: u8| {
            let (w, h) = (150u32, 300u32);
            let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(w, h);
            for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
                let y = (i as u32 / w) * 255 / h;
                *px = slint::Rgb8Pixel { r: hue, g: (40 + y / 3) as u8, b: (220 - y / 2) as u8 };
            }
            slint::Image::from_rgb8(buf)
        };
        g.set_detail(mk("org.videolan.vlc", "VLC", "Plays every video and music file", "Open", false, 0.0));
        g.set_detail_meta("Version 3.6.2  ·  38 MB  ·  VideoLAN  ·  GPL-2.0  ·  Updated 12 Nov 2026".into());
        g.set_detail_desc("VLC is a free and open source cross-platform multimedia player that plays most multimedia files, discs, devices and network streams. Subtitles, chapters, equalizer, picture in picture and audio boost included.".into());
        g.set_detail_shots(slint::ModelRc::new(slint::VecModel::from(vec![shot_img(240), shot_img(120), shot_img(30)])));
        g.set_detail_open(true);
        ctx.advance(900);
        ctx.shot("store-detail");
        g.set_detail(mk("app.organicmaps", "Organic Maps", "Offline maps for travellers", "Downloading 9 MB of 21 MB", true, 0.43));
        g.set_detail_desc("Detailed offline maps for hiking, cycling and driving, with search and turn by turn directions. No ads, no tracking.".into());
        g.set_detail_meta("Version 2026.11  ·  21 MB  ·  Organic Maps  ·  Apache-2.0".into());
        g.set_detail_shots(slint::ModelRc::new(slint::VecModel::from(Vec::<slint::Image>::new())));
        ctx.advance(400);
        ctx.shot("store-detail-busy");
        g.set_detail_open(false);
        ctx.advance(600);
        g.set_tab(1);
        ctx.advance(400);
        ctx.shot("store-linux");
        g.set_tab(2);
        ctx.advance(400);
        ctx.shot("store-system");
        g.invoke_search("ra".into());
        ctx.advance(400);
        ctx.shot("store-search");
        g.invoke_search("".into());
        cheip_shell::ctl_store::open_detail(&ui, "sys:weather");
        ctx.advance(800);
        ctx.shot("store-system-detail");
        g.set_detail_open(false);
        ctx.advance(600);
        ui.global::<AppOpts>().invoke_show("weather".into());
        ctx.advance(400);
        ctx.shot("app-options");
        ui.global::<AppOpts>().set_open(false);
        ctx.advance(600);
        shell.invoke_close_app();
        ctx.advance(800);
        open("phone");
        ctx.advance(900);
        ui.global::<Phone>().set_tab(std::env::var("CHEIP_PHONE_TAB").ok().and_then(|v| v.parse().ok()).unwrap_or(2));
        ctx.advance(400);
        ctx.shot("phone-contacts");
        tap(273.0, 516.0);
        ctx.advance(600);
        ctx.shot("phone-new-contact");
        let (cx, cy) = std::env::var("CHEIP_CHIP").ok().and_then(|v| { let mut i = v.split(','); Some((i.next()?.parse().ok()?, i.next()?.parse().ok()?)) }).unwrap_or((60.0f32, 294.0f32));
        tap(cx, cy);
        ctx.advance(600);
        ctx.shot("phone-country");
        shell.invoke_close_app();
        ctx.advance(800);
        open("messages");
        ctx.advance(900);
        tap(275.0, 588.0);
        ctx.advance(600);
        ctx.shot("messages-new");
        // every Cheip app with its gear, and the options of a few
        if let Ok(mut o) = cheip_shell::controller::OPTIONAL_ON.lock() {
            o.extend(["2048", "tower", "weather", "music", "radio"].map(String::from));
        }
        cheip_shell::ctl_audio::preview(&ui);
        for app in ["camera", "clock", "notes", "calculator", "calendar", "files", "store", "detox", "music", "2048", "tower"] {
            shell.invoke_close_app();
            ctx.advance(500);
            open(app);
            ctx.advance(900);
            ctx.shot(&format!("app-{app}"));
            if app == "calendar" {
                tap(180.0, 490.0);
                ctx.advance(700);
                ctx.shot("calendar-edit");
                tap(330.0, 140.0);
                ctx.advance(200);
                tap(180.0, 100.0);
                ctx.advance(600);
                ui.global::<Cal>().invoke_select(10);
                ctx.advance(400);
                ctx.shot("calendar-empty-day");
                tap(304.0, 584.0);
                ctx.advance(700);
                ctx.shot("calendar-new");
                tap(180.0, 100.0);
                ctx.advance(600);
            }
        }
        for app in ["phone", "browser", "store"] {
            ui.global::<AppOpts>().invoke_show(app.into());
            ctx.advance(600);
            ctx.shot(&format!("options-{app}"));
            ui.global::<AppOpts>().set_open(false);
            ctx.advance(400);
        }
        shell.invoke_close_app();
        ctx.advance(600);
        open("settings");
        ctx.advance(900);
        ui.global::<Settings>().invoke_open_page("devices".into());
        ctx.advance(700);
        ctx.shot("settings-usb");
        let d = |m: &str, n: &str, p: bool, c: bool| cheip_shell::system::BtDev { mac: m.into(), name: n.into(), paired: p, connected: c };
        cheip_shell::ctl_settings::demo_bt(
            &ui,
            vec![
                d("11:22:33:44:55:66", "JBL Flip 4", true, true),
                d("22:33:44:55:66:77", "Car audio", true, false),
                d("33:44:55:66:77:88", "Sony WH-1000XM3", false, false),
            ],
        );
        ctx.advance(700);
        ctx.shot("settings-bluetooth");
        // an outside app opening: the Cheip loader, then its first start note
        shell.invoke_close_app();
        ctx.advance(500);
        open("browser");
        shell.set_wl_app(true);
        shell.set_wl_has_frame(false);
        shell.set_wl_status("Opening…".into());
        ctx.advance(450);
        ctx.shot("app-opening");
        shell.set_wl_status("Starting Android. The first time today takes a minute or two".into());
        ctx.advance(900);
        ctx.shot("app-opening-android");
        return;
    }

    if splash {
        ui.global::<Style>().invoke_set_wallpaper(1);
        for (ms, name) in [(150u64, "boot-1"), (450, "boot-2"), (900, "boot-3"), (1700, "boot-4"), (700, "boot-5")] {
            ctx.advance(ms);
            ctx.shot(name);
        }
        return;
    }
    ctx.advance(600);
    if std::env::var("CHEIP_EMPTY").is_ok() {
        use cheip_shell::{Msg, Notes, Phone};
        ui.global::<Msg>().set_threads(Default::default());
        ui.global::<Notes>().set_notes(Default::default());
        for (app, tab, name) in [("phone", 1, "empty-recents"), ("phone", 2, "empty-contacts"), ("messages", 0, "empty-messages"), ("notes", 0, "empty-notes")] {
            open(app);
            ctx.advance(700);
            if app == "phone" {
                let p = ui.global::<Phone>();
                p.set_recents(Default::default());
                p.set_contacts(Default::default());
                p.set_tab(tab);
                ctx.advance(200);
            }
            ctx.shot(name);
            shell.invoke_close_app();
            ctx.advance(600);
        }
        return;
    }
    // CHEIP_CHROME: the system around the apps (shade, three buttons) at
    // this size, for landscape and tablet checks
    if std::env::var("CHEIP_CHROME").is_ok() {
        ctx.advance(600);
        ctx.shot("chrome-lock");
        shell.invoke_unlock();
        ctx.advance(900);
        ctx.shot("chrome-home");
        shell.set_controls_open(true);
        ctx.advance(900);
        ctx.shot("chrome-shade");
        shell.set_controls_open(false);
        ctx.advance(900);
        ui.global::<Sys>().set_nav_buttons(true);
        ctx.advance(300);
        ctx.shot("chrome-home-buttons");
        open("settings");
        ctx.advance(900);
        ctx.shot("chrome-app-buttons");
        // the keyboard over an app (as for an outside app's field), with
        // two copied texts in the clipboard
        ui.global::<cheip_shell::Kbd>().set_clips(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from("cheipstudio.org"), slint::SharedString::from("See you at 8")])));
        shell.set_wl_app(true);
        shell.set_wl_kb(true);
        ctx.advance(500);
        ctx.shot("chrome-keyboard");
        shell.set_wl_kb(false);
        shell.set_wl_app(false);
        ctx.advance(300);
        shell.invoke_close_app();
        ctx.advance(700);
        shell.set_screen(ScreenId::Switcher);
        ctx.advance(900);
        ctx.shot("chrome-switcher");
        shell.set_screen(ScreenId::Home);
        // the phone's own Home and Back keys chosen: nothing on the screen
        let y = ui.global::<Sys>();
        y.set_has_nav_keys(true);
        y.set_nav_buttons(false);
        y.set_nav_keys(true);
        ctx.advance(600);
        ctx.shot("chrome-home-keys");
        open("settings");
        ctx.advance(700);
        set.invoke_open_page("gestures".into());
        ctx.advance(500);
        ctx.shot("chrome-settings-keys");
        shell.invoke_close_app();
        ctx.advance(600);
        return;
    }
    // CHEIP_ALLAPPS: every system app's first screen (with CHEIP_W/CHEIP_H for
    // landscape and tablet layouts)
    if let Ok(list) = std::env::var("CHEIP_ALLAPPS") {
        if let Ok(mut o) = cheip_shell::controller::OPTIONAL_ON.lock() {
            o.extend(["2048", "tower", "weather", "music", "radio"].map(String::from));
        }
        cheip_shell::ctl_audio::preview(&ui);
        let all = ["settings", "files", "store", "weather", "phone", "messages", "browser", "clock", "calendar", "notes", "calculator", "camera", "music", "radio", "detox", "2048", "tower"];
        for a in all.iter().filter(|a| list.is_empty() || list == "1" || list.split(',').any(|x| x == **a)) {
            open(a);
            ctx.advance(900);
            ctx.shot(&format!("all-{a}"));
            shell.invoke_close_app();
            ctx.advance(700);
        }
        return;
    }
    // CHEIP_APPS: the built-in apps' newer screens (notes checklists, files
    // selection, phone, messages, storage), quickly, for a layout check
    if std::env::var("CHEIP_APPS").is_ok() {
        use slint::platform::PointerEventButton as B;
        let press = |x: f32, y: f32| window.dispatch_event(WindowEvent::PointerPressed { position: slint::LogicalPosition::new(x, y), button: B::Left });
        let release = |x: f32, y: f32| window.dispatch_event(WindowEvent::PointerReleased { position: slint::LogicalPosition::new(x, y), button: B::Left });
        let only = std::env::var("CHEIP_APPS").unwrap_or_default();
        let want = |a: &str| only.is_empty() || only == "1" || only.split(',').any(|x| x == a);
        if want("notes") {
            open("notes");
            ctx.advance(800);
            ctx.shot("apps-notes");
            press(90.0, 200.0); release(90.0, 200.0);
            ctx.advance(800);
            ctx.shot("apps-notes-checklist");
            shell.invoke_close_app();
            ctx.advance(600);
        }
        if want("files") {
            open("files");
            ctx.advance(800);
            ui.global::<cheip_shell::Files>().invoke_open_storage();
            ctx.advance(500);
            ctx.shot("apps-files-folder");
            press(120.0, 125.0);
            ctx.advance(700);
            release(120.0, 125.0);
            ctx.advance(300);
            press(120.0, 189.0); release(120.0, 189.0);
            ctx.advance(400);
            ctx.shot("apps-files-select");
            ui.global::<cheip_shell::Files>().set_busy(true);
            ui.global::<cheip_shell::Files>().set_busy_label("Copying 2 items".into());
            ctx.advance(300);
            ctx.shot("apps-files-busy");
            ui.global::<cheip_shell::Files>().set_busy(false);
            ui.global::<cheip_shell::Files>().invoke_clip("move".into());
            ui.global::<cheip_shell::Files>().set_status("2 items copied".into());
            ctx.advance(400);
            ctx.shot("apps-files-paste");
            ui.global::<cheip_shell::Files>().invoke_cancel_clip();
            shell.invoke_close_app();
            ctx.advance(600);
        }
        if want("phone") {
            use cheip_shell::Phone;
            open("phone");
            ctx.advance(800);
            ui.global::<Phone>().set_tab(0);
            ui.global::<Phone>().set_dial("448".into());
            ui.global::<Phone>().invoke_dial_search("448".into());
            ctx.advance(300);
            ctx.shot("apps-phone-keypad");
            ui.global::<Phone>().set_dial("".into());
            ui.global::<Phone>().set_tab(1);
            ctx.advance(300);
            ctx.shot("apps-phone-recents");
            press(150.0, 170.0); release(150.0, 170.0);
            ctx.advance(600);
            ctx.shot("apps-phone-sheet");
            ui.global::<Phone>().set_tab(2);
            ctx.advance(600);
            ctx.shot("apps-phone-contacts");
            ui.global::<Phone>().invoke_call("+393331234567".into());
            ctx.advance(700);
            ui.global::<Phone>().set_call_muted(true);
            ctx.advance(300);
            ctx.shot("apps-phone-call");
            ui.global::<Phone>().invoke_hangup();
            ctx.advance(600);
            shell.invoke_close_app();
            ctx.advance(600);
        }
        if want("messages") {
            open("messages");
            ctx.advance(800);
            ctx.shot("apps-messages");
            // multi-select: a long press on one conversation, a tap on another
            press(150.0, 136.0);
            ctx.advance(700);
            release(150.0, 136.0);
            ctx.advance(300);
            press(150.0, 214.0); release(150.0, 214.0);
            ctx.advance(400);
            ctx.shot("apps-messages-select");
            ui.global::<cheip_shell::Msg>().invoke_clear_selection();
            ctx.advance(400);
            press(150.0, 136.0); release(150.0, 136.0);
            ctx.advance(800);
            ctx.shot("apps-messages-thread");
            ui.global::<cheip_shell::Msg>().invoke_select_msg(0);
            ui.global::<cheip_shell::Msg>().invoke_select_msg(2);
            ctx.advance(400);
            ctx.shot("apps-messages-thread-select");
            ui.global::<cheip_shell::Msg>().invoke_clear_selection();
            shell.invoke_close_app();
            ctx.advance(600);
        }
        if want("storage") {
            open("settings");
            ctx.advance(800);
            ui.global::<cheip_shell::Settings>().set_page("storage".into());
            ui.global::<cheip_shell::Settings>().invoke_storage_scan();
            ctx.advance(800);
            ctx.shot("apps-storage");
        }
        return;
    }
    if std::env::var("CHEIP_SETUP").is_ok() {
        let g = ui.global::<cheip_shell::Setup>();
        g.set_show(true);
        for step in [0, 5, 1, 2] {
            g.set_step(step);
            ctx.advance(500);
            ctx.shot(&format!("setup-{step}"));
        }
        g.set_step(5);
        ctx.advance(300);
        cheip_shell::ctl_clock::open_zone_picker(&ui);
        ctx.advance(700);
        ctx.shot("setup-zone-list");
        ui.global::<cheip_shell::Clock>().set_city_picking(false);
        g.set_show(false);
        shell.invoke_unlock();
        ctx.advance(500);
        ui.global::<cheip_shell::Settings>().invoke_open_page("datetime".into());
        open("settings");
        ctx.advance(900);
        ctx.shot("settings-datetime");
        return;
    }
    ctx.advance(600);
    // CHEIP_SITE: the website gallery. Only what the Lumia runs today: no Wi-Fi or cell icons
    // CHEIP_OPENTEST: open one app, close it, open another: the second must grow from its own icon
    if std::env::var("CHEIP_OPENTEST").is_ok() {
        shell.invoke_unlock();
        ctx.advance(900);
        shell.invoke_open_app("clock".into(), 260.0, 120.0, 56.0);
        ctx.advance(600);
        shell.invoke_close_app();
        ctx.advance(600);
        shell.invoke_open_app("files".into(), 30.0, 120.0, 56.0);
        ctx.shot("open-0");
        for ms in [16u64, 60, 100, 150] {
            ctx.advance(ms);
            ctx.shot(&format!("open-{ms}"));
        }
        return;
    }
    // CHEIP_NIGHT: the screens changed in 0.4.75
    if std::env::var("CHEIP_NIGHT").is_ok() {
        shell.invoke_unlock();
        ctx.advance(900);
        ctx.shot("home");
        let clk = ui.global::<cheip_shell::Clock>();
        clk.set_timer_state(1);
        clk.set_timer_label("4:32".into());
        clk.set_next_alarm("Mon 07:00".into());
        shell.set_controls_open(true);
        ctx.advance(900);
        ctx.shot("controls");
        shell.set_controls_open(false);
        clk.set_timer_state(0);
        ctx.advance(600);
        shell.invoke_open_app("calendar".into(), 100.0, 300.0, 56.0);
        ctx.advance(900);
        ctx.shot("calendar");
        shell.invoke_close_app();
        ctx.advance(600);
        clk.set_tab(1);
        shell.invoke_open_app("clock".into(), 100.0, 300.0, 56.0);
        ctx.advance(900);
        ctx.shot("worldclock");
        clk.invoke_city_add();
        ctx.advance(600);
        ctx.shot("citypicker");
        clk.set_city_picking(false);
        shell.invoke_close_app();
        ctx.advance(600);
        let g = ui.global::<cheip_shell::Setup>();
        g.set_show(true);
        for step in 1..3 {
            g.set_step(step);
            ctx.advance(600);
            ctx.shot(&format!("setup-{step}"));
        }
        return;
    }
    // CHEIP_SWTEST: the app switcher and a password field
    if std::env::var("CHEIP_SWTEST").is_ok() {
        shell.invoke_unlock();
        ctx.advance(900);
        for (a, mb) in [("files", 38), ("notes", 21), ("calculator", 9)] {
            cheip_shell::ctl_mem::seed(a, mb);
        }
        for a in ["clock", "files", "settings", "calculator", "notes"] {
            shell.invoke_open_app(a.into(), 100.0, 300.0, 56.0);
            ctx.advance(600);
            shell.invoke_close_app();
            ctx.advance(500);
        }
        cheip_shell::ctl_mem::mark_killed("files");
        ui.global::<cheip_shell::Sys>().set_mem_used(782);
        ui.global::<cheip_shell::Sys>().set_mem_total(1024);
        shell.set_screen(ScreenId::Switcher);
        ctx.advance(900);
        ctx.shot("switcher");
        shell.invoke_close_recent("notes".into());
        ctx.advance(300);
        ctx.shot("switcher-freed");
        shell.set_screen(ScreenId::Home);
        ctx.advance(900);
        // a folder: the second app dropped on the first
        shell.invoke_merge_apps(1, 0);
        ctx.advance(600);
        shell.invoke_merge_apps(1, 0);
        ctx.advance(600);
        ctx.shot("home-folder");
        let first = shell.get_apps().row_data(0).map(|a| a.id).unwrap_or_default();
        shell.invoke_open_folder(first);
        ctx.advance(800);
        ctx.shot("folder-open");
        shell.set_folder_open(false);
        ctx.advance(400);
        // the big widget
        ui.global::<cheip_shell::Sys>().set_w_hero(true);
        ctx.advance(700);
        ctx.shot("home-hero");
        shell.set_edit_mode(true);
        ctx.advance(300);
        ui.global::<cheip_shell::Sys>().set_hero_sheet(true);
        ctx.advance(600);
        ctx.shot("hero-sheet");
        ui.global::<cheip_shell::Sys>().set_hero_sheet(false);
        shell.set_edit_mode(false);
        ctx.advance(400);
        // two volume bars while music plays
        ui.global::<cheip_shell::Sys>().set_media_active(true);
        ui.global::<cheip_shell::Sys>().set_media_volume(0.7);
        shell.set_volume_hud(true);
        ctx.advance(600);
        ctx.shot("volume-two");
        shell.set_volume_hud(false);
        cheip_shell::controller::toast(&ui, "File transfer on: the computer sees the phone");
        ctx.advance(600);
        ctx.shot("snackbar");
        ctx.advance(3000);
        // Battery page
        shell.invoke_open_app("settings".into(), 100.0, 300.0, 56.0);
        ctx.advance(900);
        ui.global::<cheip_shell::Settings>().invoke_open_page("battery".into());
        ctx.advance(300);
        cheip_shell::ctl_battery::demo(&ui);
        ctx.advance(600);
        ctx.shot("battery");
        ui.global::<cheip_shell::Sys>().set_standby_sheet(true);
        ctx.advance(600);
        ctx.shot("battery-standby");
        ui.global::<cheip_shell::Sys>().set_standby_sheet(false);
        shell.invoke_close_app();
        ctx.advance(600);
        // Detox on the lock screen
        ui.global::<DetoxG>().set_active(true);
        shell.set_screen(ScreenId::Lock);
        ctx.advance(900);
        ctx.shot("lock-detox");
        return;
    }
    if std::env::var("CHEIP_SITE").is_ok() {
        let sys = ui.global::<cheip_shell::Sys>();
        sys.set_has_wifi(false);
        sys.set_has_cell(false);
        sys.set_wifi_on(false);
        let style = ui.global::<Style>();
        style.invoke_set_icon_pack(0);
        style.invoke_set_icon_shape(2);
        style.invoke_set_wallpaper(1);
        ctx.advance(800);
        ctx.shot("lock");
        shell.invoke_unlock();
        ctx.advance(900);
        for w in 0..5 {
            style.invoke_set_wallpaper(w);
            ctx.advance(900);
            ctx.shot(&format!("wp{w}"));
        }
        for (pack, wp) in [(1, 4), (2, 2), (3, 0), (3, 3)] {
            style.invoke_set_wallpaper(wp);
            style.invoke_set_icon_pack(pack);
            ctx.advance(900);
            ctx.shot(&format!("pack{pack}-wp{wp}"));
        }
        style.invoke_set_icon_pack(0);
        for shape in [0, 1, 3, 4] {
            style.invoke_set_icon_shape(shape);
            ctx.advance(700);
            ctx.shot(&format!("shape{shape}"));
        }
        style.invoke_set_icon_shape(2);
        style.invoke_set_wallpaper(1);
        ctx.advance(800);
        shell.set_controls_open(true);
        ctx.advance(900);
        ctx.shot("controls");
        shell.set_controls_open(false);
        ctx.advance(700);
        open("settings");
        ctx.advance(800);
        ctx.shot("settings");
        set.invoke_open_page("style".into());
        ctx.advance(700);
        ctx.shot("style");
        set.invoke_open_page("".into());
        shell.invoke_close_app();
        ctx.advance(600);
        cheip_shell::ctl_files::index(&ui, &st, false);
        open("files");
        ctx.advance(800);
        let files = ui.global::<Files>();
        files.invoke_open_category("downloads".into());
        ctx.advance(300);
        let i = st.borrow().fx.list.iter().position(|e| e.name.ends_with(".apk")).unwrap_or(0) as i32;
        files.invoke_open(i);
        ctx.advance(900);
        ctx.shot("apk-sheet");
        files.set_apk_shown(false);
        files.invoke_open_category("images".into());
        {
            let list = st.borrow().fx.list.clone();
            let res = cheip_shell::ctl_files::build_meta(&list);
            let mut s = st.borrow_mut();
            cheip_shell::ctl_files::apply_meta(&ui, &mut s, res);
        }
        ctx.advance(400);
        ctx.shot("gallery");
        shell.invoke_close_app();
        ctx.advance(600);
        for (app, name) in [("clock", "clock"), ("calendar", "calendar"), ("calculator", "calculator"), ("notes", "notes")] {
            open(app);
            ctx.advance(900);
            ctx.shot(name);
            shell.invoke_close_app();
            ctx.advance(600);
        }
        style.invoke_set_theme(1);
        style.invoke_set_wallpaper(0);
        ctx.advance(900);
        ctx.shot("light-home");
        open("settings");
        ctx.advance(800);
        ctx.shot("light-settings");
        return;
    }
    if std::env::var("CHEIP_M3").is_ok() {
        let style = ui.global::<Style>();
        let clock = ui.global::<Clock>();
        style.invoke_set_wallpaper(1);
        ctx.advance(800);
        ctx.shot("m3-lock");
        if std::env::var("CHEIP_APK").is_ok() {
            shell.invoke_unlock();
            cheip_shell::ctl_files::index(&ui, &st, false);
            open("files");
            ctx.advance(800);
            let files = ui.global::<Files>();
            files.invoke_open_category("downloads".into());
            ctx.advance(300);
            ctx.shot("apk-downloads");
            let i = st.borrow().fx.list.iter().position(|e| e.name.ends_with(".apk")).unwrap_or(0) as i32;
            files.invoke_open(i);
            ctx.advance(900);
            ctx.shot("apk-sheet");
            files.invoke_apk_install();
            ctx.advance(400);
            ctx.shot("apk-installing");
            ctx.advance(1000);
            ctx.advance(800);
            ctx.shot("apk-done");
            files.set_apk_shown(false);
            shell.invoke_close_app();
            ctx.advance(800);
            ctx.shot("apk-home");
            return;
        }
        shell.invoke_unlock();
        ctx.advance(900);
        ctx.shot("m3-home");
        shell.set_controls_open(true);
        ctx.advance(900);
        ctx.shot("m3-controls");
        shell.set_controls_open(false);
        ctx.advance(700);
        open("settings");
        ctx.advance(800);
        ctx.shot("m3-settings");
        // Settings search: results from every page
        set.set_query("bright".into());
        set.invoke_search("bright".into());
        ctx.advance(500);
        ctx.shot("m3-settings-search");
        set.set_query("".into());
        set.invoke_search("".into());
        ctx.advance(300);
        set.invoke_open_page("style".into());
        ctx.advance(700);
        ctx.shot("m3-style");
        set.invoke_open_page("display".into());
        ctx.advance(700);
        ctx.shot("m3-display");
        set.invoke_open_page("".into());
        shell.invoke_close_app();
        ctx.advance(600);
        open("clock");
        ctx.advance(800);
        ctx.shot("m3-alarms");
        clock.set_city_mode(0);
        clock.invoke_city_choose("Tokyo".into());
        clock.invoke_city_choose("New York".into());
        clock.set_tab(1);
        ctx.advance(500);
        ctx.shot("m3-worldclock");
        clock.set_tab(2);
        clock.set_timer_input("500".into());
        ctx.advance(500);
        ctx.shot("m3-timer-input");
        clock.invoke_timer_start();
        ctx.advance(400);
        std::thread::sleep(std::time::Duration::from_millis(1300));
        ctx.advance(200);
        ctx.shot("m3-timer");
        clock.invoke_timer_reset();
        clock.set_tab(3);
        clock.invoke_sw_toggle();
        std::thread::sleep(std::time::Duration::from_millis(700));
        clock.invoke_sw_lap();
        std::thread::sleep(std::time::Duration::from_millis(900));
        ctx.advance(300);
        ctx.shot("m3-stopwatch");
        clock.invoke_sw_toggle();
        clock.set_ring_kind("alarm".into());
        clock.set_ring_label("Work".into());
        clock.set_ring_time("07:00".into());
        clock.set_ringing(true);
        ctx.advance(800);
        ctx.shot("m3-ringing");
        clock.set_ringing(false);
        shell.invoke_close_app();
        ctx.advance(700);
        // Tema chiaro e altro sfondo
        style.invoke_set_theme(1);
        style.invoke_set_wallpaper(0);
        ctx.advance(800);
        ctx.shot("m3-home-light");
        shell.set_controls_open(true);
        ctx.advance(900);
        ctx.shot("m3-controls-light");
        shell.set_controls_open(false);
        ctx.advance(700);
        open("settings");
        ctx.advance(800);
        ctx.shot("m3-settings-light");
        set.invoke_open_page("".into());
        shell.invoke_close_app();
        ctx.advance(600);
        open("clock");
        clock.set_tab(0);
        ctx.advance(800);
        ctx.shot("m3-alarms-light");
        shell.invoke_close_app();
        ctx.advance(600);
        style.invoke_set_icon_pack(1);
        style.invoke_set_icon_shape(1);
        style.invoke_set_wallpaper(2);
        ctx.advance(800);
        ctx.shot("m3-home-colorful");
        style.invoke_set_theme(0);
        style.invoke_set_icon_pack(0);
        style.invoke_set_icon_shape(3);
        style.invoke_set_wallpaper(3);
        ctx.advance(800);
        ctx.shot("m3-home-bloom");
        return;
    }
    ctx.shot("blocco");

    shell.invoke_unlock();
    ctx.advance(800);
    ctx.shot("home");
    if std::env::var("CHEIP_BATTERY").is_ok() {
        let sys = ui.global::<Sys>();
        for (n, lv, ch, eco) in [("78", 78, false, false), ("100", 100, false, false), ("54c", 54, true, false), ("12", 12, false, false), ("40s", 40, false, true), ("5c", 5, true, false)] {
            sys.set_battery(lv); sys.set_charging(ch); sys.set_eco_on(eco);
            ctx.advance(900);
            ctx.shot(&format!("bat-{n}"));
        }
        return;
    }

    shell.set_searching(true);
    ctx.advance(300);
    ctx.shot("ricerca");
    shell.set_searching(false);

    shell.invoke_open_app("phone".into(), 152.0, 530.0, 48.0);
    ctx.advance(80);
    ctx.shot("apertura-app");
    ctx.advance(700);
    ui.global::<Phone>().set_dial("3331234".into());
    ctx.advance(400);
    ctx.shot("telefono");
    ui.global::<Phone>().set_dial("".into());
    ui.global::<Phone>().set_tab(1);
    ctx.advance(200);
    ctx.shot("telefono-recenti");
    ui.global::<Phone>().invoke_call("+393331234567".into());
    ctx.advance(700);
    ctx.shot("chiamata");
    ui.global::<Phone>().set_call_pad(true);
    ui.global::<Phone>().set_call_tones("1#".into());
    ctx.advance(500);
    ctx.shot("chiamata-tastierino");
    ui.global::<Phone>().set_call_pad(false);
    ui.global::<Phone>().invoke_hangup();
    ctx.advance(700);

    shell.invoke_close_app();
    ctx.advance(600);
    open("messages");
    ctx.advance(700);
    ctx.shot("messaggi");
    ui.global::<Msg>().invoke_open_thread("+393331234567".into());
    ctx.advance(300);
    ctx.shot("conversazione");
    ui.global::<Msg>().invoke_close_thread();

    // Cheip Web: the native bar, address field, tabs and menu (the page
    // itself is WebKit's, its screenshots come from the browser test in CI)
    shell.invoke_close_app();
    ctx.advance(600);
    {
        let w = ui.global::<WebG>();
        w.set_url("https://en.wikipedia.org/wiki/Nokia_Lumia_735".into());
        w.set_host("en.wikipedia.org".into());
        w.set_title("Nokia Lumia 735".into());
        w.set_loading(true);
        w.set_progress(0.6);
        w.set_can_back(true);
        let t = |a: &str, h: &str| WebTab { title: a.into(), host: h.into(), url: format!("https://{h}/").into() };
        w.set_tabs(slint::ModelRc::new(slint::VecModel::from(vec![t("Nokia Lumia 735", "en.wikipedia.org"), t("Cheip OS", "cheipstudio-cmyk.github.io"), t("Weather in Sesto Calende", "html.duckduckgo.com")])));
        w.set_cur(0);
        w.set_suggestions(slint::ModelRc::new(slint::VecModel::from(vec![
            WebTab { title: "lumia".into(), host: "Search".into(), url: "".into() },
            t("Nokia Lumia 735", "en.wikipedia.org"),
            t("Lumia 735 specs", "gsmarena.com"),
        ])));
    }
    open("browser");
    ctx.advance(900);
    ctx.shot("browser");
    ui.global::<WebG>().set_menu_open(true);
    ctx.advance(600);
    ctx.shot("browser-menu");
    ui.global::<WebG>().set_menu_open(false);
    ui.global::<WebG>().set_tabs_open(true);
    ctx.advance(600);
    ctx.shot("browser-tabs");
    ui.global::<WebG>().set_tabs_open(false);
    ui.global::<WebG>().set_editing(true);
    ctx.advance(800);
    ctx.shot("browser-address");
    ui.global::<WebG>().set_editing(false);
    // games and weather (added from the Store)
    if let Ok(mut o) = cheip_shell::controller::OPTIONAL_ON.lock() {
        o.extend(["2048".to_string(), "tower".to_string(), "weather".to_string()]);
    }
    if let Ok(mut o) = cheip_shell::controller::OPTIONAL_ON.lock() {
        o.extend(["music".to_string(), "radio".to_string()]);
    }
    cheip_shell::ctl_audio::preview(&ui);
    for app in ["music", "radio"] {
        shell.invoke_close_app();
        ctx.advance(500);
        open(app);
        ctx.advance(900);
        ctx.shot(app);
    }
    ui.global::<Audio>().set_full(true);
    ctx.advance(600);
    ctx.shot("now-playing");
    ui.global::<Audio>().set_full(false);
    cheip_shell::ctl_weather::preview(&ui);
    shell.invoke_close_app();
    ctx.advance(500);
    open("weather");
    ctx.advance(300);
    ui.global::<Weather>().set_adding(false);
    ui.global::<Weather>().set_loading(false);
    cheip_shell::ctl_weather::preview(&ui);
    ctx.advance(900);
    ctx.shot("weather");
    // 2048: a few moves, then the frame in the middle of a slide
    shell.invoke_close_app();
    ctx.advance(500);
    for d in [0, 2, 1, 3, 0, 2, 0, 2, 1, 2] {
        ui.global::<Games>().invoke_tw_swipe(d);
        ctx.advance(300);
    }
    open("2048");
    ctx.advance(900);
    ctx.shot("2048");
    ui.global::<Games>().invoke_tw_swipe(3);
    ctx.advance(60);
    ctx.shot("2048-move");
    ctx.advance(600);
    // Tower: start screen, a tower in progress, the end
    shell.invoke_close_app();
    ctx.advance(500);
    open("tower");
    ctx.advance(900);
    ctx.shot("tower-start");
    cheip_shell::ctl_games::preview_tower(&ui, 11);
    ctx.advance(900);
    ctx.shot("tower");
    ui.global::<Games>().invoke_tower_tap();
    ctx.advance(250);
    ctx.shot("tower-cut");
    ctx.advance(900);
    shell.invoke_close_app();
    ctx.advance(600);
    cheip_shell::ctl_files::index(&ui, &st, false);
    open("files");
    ctx.advance(700);
    ctx.shot("files");
    let files = ui.global::<Files>();
    let meta = |cat: &str| {
        files.invoke_open_category(cat.into());
        let list = st.borrow().fx.list.clone();
        let res = cheip_shell::ctl_files::build_meta(&list);
        let mut s = st.borrow_mut();
        cheip_shell::ctl_files::apply_meta(&ui, &mut s, res);
    };
    meta("images");
    ctx.advance(300);
    ctx.shot("gallery");
    files.invoke_open(3);
    ctx.advance(300);
    ctx.shot("photo");
    files.invoke_close_viewer();
    meta("videos");
    ctx.advance(300);
    ctx.shot("videos");
    files.invoke_open(0);
    ctx.advance(1200);
    files.set_pos_label("1:12".into());
    files.set_dur_label("3:23".into());
    files.set_progress(0.35);
    ctx.shot("video-player");
    files.invoke_close_viewer();
    meta("audio");
    files.invoke_open(0);
    ctx.advance(1500);
    std::thread::sleep(std::time::Duration::from_millis(1200));
    ctx.advance(600);
    files.set_pos_label("1:12".into());
    files.set_dur_label("3:07".into());
    files.set_progress(0.38);
    ctx.shot("music-player");
    files.set_audio_full(false);
    ctx.advance(300);
    ctx.shot("music");
    files.invoke_stop_audio();
    meta("documents");
    ctx.advance(300);
    ctx.shot("documents");
    let pdf_idx = st.borrow().fx.list.iter().position(|e| e.name.ends_with(".pdf")).unwrap_or(0) as i32;
    files.invoke_open(pdf_idx);
    ctx.advance(300);
    ctx.shot("pdf");
    files.invoke_close_viewer();
    let doc_idx = st.borrow().fx.list.iter().position(|e| e.name.ends_with(".docx")).unwrap_or(0) as i32;
    files.invoke_open(doc_idx);
    ctx.advance(300);
    ctx.shot("docx");
    files.invoke_close_viewer();
    files.invoke_open_home();

    shell.invoke_close_app();
    ctx.advance(600);
    open("settings");
    ctx.advance(700);
    ctx.shot("impostazioni");
    set.set_page("wifi".into());
    ctx.advance(300);
    ctx.shot("wifi");
    set.set_page("".into());

    shell.invoke_close_app();
    ctx.advance(600);
    {
        let sys = ui.global::<cheip_shell::Sys>();
        let secs: Vec<cheip_shell::LogSection> = [
            ("Battery & charging", "64% plugged in\npower [bif:Charging,dcin:on0,usbin:on1] vbat 3912mV\nsmbb-bif: max 1000000 status Charging health Good"),
            ("Performance", "cpu 0-3 787/787 MHz performance\nload 0.42 0.30 0.21\nlongest UI stall 34 ms"),
            ("Wi-Fi", "net [lo,usb0,wlan0]\ncopied wcnss.mbn"),
            ("USB", "usb udc[ci_hdrc.0=configured]"),
        ].iter().map(|(t, b)| cheip_shell::LogSection { title: (*t).into(), body: (*b).into() }).collect();
        sys.set_log_sections(slint::ModelRc::new(slint::VecModel::from(secs)));
    }
    open("log");
    ctx.advance(700);
    ctx.shot("log");
    shell.invoke_close_app();
    ctx.advance(600);
    open("calendar");
    ctx.advance(700);
    ctx.shot("calendario");
    shell.invoke_close_app();
    ctx.advance(600);
    open("notes");
    ctx.advance(700);
    ctx.shot("note");
    shell.invoke_close_app();
    ctx.advance(600);
    open("calculator");
    ctx.advance(300);
    for k in ["1", "2", "8", "×", "3", "+", "4", "5"] { ui.global::<cheip_shell::Calc>().invoke_key(k.into()); }
    ctx.advance(400);
    ctx.shot("calcolatrice");

    shell.invoke_close_app();
    ctx.advance(600);
    shell.set_controls_open(true);
    ctx.advance(700);
    ctx.shot("controlli");
    shell.set_controls_open(false);
    ctx.advance(700);
    shell.set_screen(ScreenId::Switcher);
    ctx.advance(700);
    ctx.shot("app-aperte");
    {
        use slint::platform::PointerEventButton as B;
        let at = |x: f32, y: f32| slint::LogicalPosition::new(x, y);
        // a card half thrown to the right
        window.dispatch_event(WindowEvent::PointerPressed { position: at(180.0, 330.0), button: B::Left });
        for dx in [12.0, 40.0, 80.0, 110.0] {
            window.dispatch_event(WindowEvent::PointerMoved { position: at(180.0 + dx, 332.0) });
            ctx.advance(16);
        }
        ctx.advance(100);
        ctx.shot("app-swipe");
        window.dispatch_event(WindowEvent::PointerReleased { position: at(290.0, 332.0), button: B::Left });
        ctx.advance(600);
        // scrolling back through the stack
        window.dispatch_event(WindowEvent::PointerPressed { position: at(180.0, 300.0), button: B::Left });
        for dy in [12.0, 50.0, 100.0, 150.0] {
            window.dispatch_event(WindowEvent::PointerMoved { position: at(181.0, 300.0 + dy) });
            ctx.advance(16);
        }
        ctx.advance(100);
        ctx.shot("app-scroll");
        window.dispatch_event(WindowEvent::PointerReleased { position: at(181.0, 450.0), button: B::Left });
        ctx.advance(800);
        ctx.shot("app-scrolled");
    }

    // Tavola riassuntiva
    let (tw, th) = (w_px() / 2, h_px() / 2);
    let cols = 7u32;
    let rows = (ctx.frames.len() as u32).div_ceil(cols);
    let gap = 24u32;
    let mut sheet = image::RgbImage::from_pixel(cols * tw + (cols + 1) * gap, rows * th + (rows + 1) * gap, image::Rgb([24, 24, 24]));
    for (i, f) in ctx.frames.iter().enumerate() {
        let small = image::imageops::resize(f, tw, th, image::imageops::FilterType::Triangle);
        let (c, r) = (i as u32 % cols, i as u32 / cols);
        image::imageops::overlay(&mut sheet, &small, (gap + c * (tw + gap)) as i64, (gap + r * (th + gap)) as i64);
    }
    sheet.save(format!("{out}/00-panoramica.png")).unwrap();
    println!("{out}/00-panoramica.png");
}
