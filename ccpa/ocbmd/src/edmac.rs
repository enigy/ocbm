//! `ocbmd edmac IFACE`: the radio firmware's energy detect off through IFACE, once per driver load (the Wi-Fi link
//! plan's ADDENDUM 29, 28 Nov 2026). A tool run of the ocbmd binary, as `ocbmd wpa` and `ocbmd jffs2-extract` are, for
//! the radio scripts: radio_ap_up.sh before hostapd starts on a 2.4 GHz channel and the station keeper (wifi_sta.sh)
//! before each supplicant start, both only with a Wi-Fi link set up (/etc/ocbm/wifi_link).
//!
//! THE FAULT (notes/radio24-bench.md). The IW416's firmware (16.92.21.p119.11, with the stock moal/mlan 437.p20) keeps
//! its energy-detect MAC (ED-MAC, the "adaptivity" of ETSI countries) on at 2.4 GHz by default, and on this board it
//! reads every 2.4 GHz channel 92-100 % busy: the transmit queues stay locked, so an AP sends no beacon (a queued
//! deauthentication was flushed unsent) and a station's join crawls or fails. 5 GHz reads 0 %. The stock driver
//! (`edmac_ctrl=0`) never touches it; with `edmac_ctrl=1` and a non-ETSI country it never clears the firmware's own
//! default either (the bench's reading of the GPL driver).
//!
//! THE FIX. Host command EDMAC_CFG (0x0130) with all five fields 0 (ed_ctrl_2g, ed_offset_2g, ed_ctrl_5g, ed_offset_5g,
//! ed_bitmap_txq_lock: mlan's own "clear"), through moal's private ioctl (SIOCDEVPRIVATE + 14, "MRVL_CMDhostcmd", what
//! NXP's mlanutl does). It lasts until the firmware is downloaded again (a driver load); hostapd restarts and BSS
//! stops and starts keep it. Benched on the dev adapter, three boots: the 2.4 GHz AP on the air (b and g/n, channels 1
//! and 6, ocbmd's own mode-ap AP among them), a client join with DHCP and no ping loss.
//!
//! VERIFIED, NOT ASSUMED: the firmware's reply is read back from the buffer moal returns (its length at byte 15, the
//! response from byte 19: command 0x8130, size, sequence, result) and its result said in one line; anything else
//! (no reply, another command, a non-zero result, the ioctl refused) is said as a failure, and is not fatal: the radio
//! then runs as its firmware has it, which is the released behaviour.
//!
//! WHERE. Only through an interface of NXP's moal driver (one with an entry under /proc/mwlan): the private ioctl and
//! the host command are that driver's, and another driver's private ioctl of the same number means something else.
//! This keys on the driver's own interface, not on a chip list (docs/wireless/01_BT_AND_RADIO.md): on every other
//! driver nothing is sent. Once per interface per driver load: [`MARK`] holds `<iface> <ifindex>` for each interface it
//! went through (an interface's ifindex is new at each load), under an flock, so the AP layer and the keeper never send
//! it twice for one load, and a driver loaded again gets it again.
//!
//! REGULATORY (decided 1 Dec 2026, the owner: shipped as is; OCBM serves US vehicles only, no regional variants):
//! energy detect is a regulatory requirement in ETSI countries (the EU and those that follow its harmonised standards),
//! and this command turns it off, on both bands, whenever a Wi-Fi link is set up. NXP's own ETSI values (1/8/1/8, txq
//! lock 0x001e00ff) silence this board just as the default does (the bench's E7).

use std::io::{Read, Seek, Write};

/// HostCmd_CMD_EDMAC_CFG (mlan's id), its response's id, and the command's whole size: an 8-byte header and 12 bytes.
pub const EDMAC_CFG: u16 = 0x0130;
const EDMAC_CFG_RESP: u16 = 0x8130;
const EDMAC_CFG_SIZE: u16 = 0x14;
/// moal's private ioctl (WOAL_ANDROID_PRIV_CMD, MLAN_ETH_PRIV): SIOCDEVPRIVATE + 14.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const MLAN_ETH_PRIV: u32 = 0x89F0 + 14;
/// The command name moal takes for a raw host command, with no NUL; the host command's length (u32) follows it.
const HOSTCMD: &[u8] = b"MRVL_CMDhostcmd";
/// The buffer handed to the driver, which copies `total_len` bytes back (4095 at most on moal 437).
const BUF_LEN: usize = 2048;
/// Where it is said that EDMAC_CFG went through an interface on this driver load: `<iface> <ifindex>` lines. tmpfs.
pub const MARK: &str = "/tmp/.radio_edmac";
/// The words each line starts with: what the bench greps for.
pub const TAG: &str = "2.4 GHz fix:";

/// The request moal's private ioctl takes: "MRVL_CMDhostcmd", the host command's length (u32 LE), the host command:
/// EDMAC_CFG, size 0x14, sequence 0, result 0, then the five fields, all 0. After the length, the bench's
/// `3001140000000000000000000000000000000000`.
pub fn request() -> Vec<u8> {
    let mut b = HOSTCMD.to_vec();
    b.extend_from_slice(&u32::from(EDMAC_CFG_SIZE).to_le_bytes());
    b.extend_from_slice(&EDMAC_CFG.to_le_bytes());
    b.extend_from_slice(&EDMAC_CFG_SIZE.to_le_bytes());
    b.extend_from_slice(&[0; 4]); // sequence, result
    b.extend_from_slice(&[0; 12]); // ed_ctrl_2g, ed_offset_2g, ed_ctrl_5g, ed_offset_5g (u16 each), txq lock (u32)
    b
}

/// The firmware's answer in the buffer moal hands back, laid out as the request (the length at 15, the response from
/// 19: command | 0x8000, size, sequence, result): the result, or why there is none. A buffer still holding the request
/// (a driver that did not answer) is no answer: its command is 0x0130, not 0x8130.
pub fn reply_result(buf: &[u8]) -> Result<u16, String> {
    let at = HOSTCMD.len();
    let u16_at = |i: usize| buf.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let len = buf.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    match (len, u16_at(at + 4), u16_at(at + 10)) {
        (Some(len), Some(EDMAC_CFG_RESP), Some(result)) if len >= 8 => Ok(result),
        (len, cmd, _) => Err(format!(
            "no EDMAC_CFG answer in the reply (length {}, command {})",
            len.map_or("none".into(), |l| l.to_string()),
            cmd.map_or("none".into(), |c| format!("{c:#06x}"))
        )),
    }
}

/// mlan's names for a host command's result.
pub fn result_name(r: u16) -> &'static str {
    match r {
        0 => "ok",
        1 => "error",
        2 => "not supported",
        4 => "busy",
        _ => "unknown",
    }
}

/// The mark says EDMAC_CFG went through `iface` at `ifindex`: on this driver load.
pub fn mark_says(text: &str, iface: &str, ifindex: u32) -> bool {
    let want = format!("{iface} {ifindex}");
    text.lines().any(|l| l.trim() == want)
}

/// The mark with `iface` at `ifindex`, any earlier line of that interface's gone.
pub fn mark_with(text: &str, iface: &str, ifindex: u32) -> String {
    let mut out: String =
        text.lines().filter(|l| !l.is_empty() && l.split_whitespace().next() != Some(iface)).map(|l| format!("{l}\n")).collect();
    out.push_str(&format!("{iface} {ifindex}\n"));
    out
}

/// `iface` is NXP's moal driver's: its `info` entry under `<root>/proc/mwlan`, `adapterN/<iface>/info` (moal 437) or
/// `<iface>/info` (older moal).
pub fn moal_iface(root: &str, iface: &str) -> bool {
    let base = std::path::PathBuf::from(format!("{root}/proc/mwlan"));
    base.join(iface).join("info").exists()
        || std::fs::read_dir(&base).is_ok_and(|d| d.flatten().any(|e| e.path().join(iface).join("info").exists()))
}

/// An interface name as the kernel takes one: 1-15 bytes, no `/`, no whitespace, not `.` or `..`.
fn plain_name(iface: &str) -> bool {
    (1..16).contains(&iface.len()) && !iface.starts_with('.') && iface.bytes().all(|b| b.is_ascii_graphic() && b != b'/')
}

/// What `ocbmd edmac IFACE` does under `root` ("" on the adapter), `send` being the ioctl (`send(iface, buffer, the
/// request's length)`): its exit code (0 sent and answered 0, or sent already on this load; 1 failed; 2 a bad name; 3
/// not moal's interface) and its one line (empty: nothing to say).
pub fn run(root: &str, iface: &str, send: impl FnOnce(&str, &mut [u8], usize) -> std::io::Result<()>) -> (i32, String) {
    if !plain_name(iface) {
        return (2, format!("{TAG} {iface:?} is no interface name: nothing sent"));
    }
    if !moal_iface(root, iface) {
        return (3, format!("{TAG} {iface}: not NXP's moal driver (no /proc/mwlan entry): no EDMAC_CFG sent"));
    }
    let not_off = |why: String| {
        (1, format!("{TAG} {iface}: energy detect NOT off (EDMAC_CFG 0x0130): {why}; non-fatal, 2.4 GHz as the firmware has it"))
    };
    let idx = std::fs::read_to_string(format!("{root}/sys/class/net/{iface}/ifindex")).ok().and_then(|t| t.trim().parse::<u32>().ok());
    let Some(idx) = idx else { return not_off("no such interface".into()) };
    // One at a time and once per interface per load: the mark, under its lock (the lock goes with the file's close). A
    // mark that cannot be opened stops nothing: the command goes anyway, unmarked.
    let mut file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(format!("{root}{MARK}")).ok();
    let mut text = String::new();
    if let Some(f) = file.as_mut() {
        // SAFETY: flock(2) on the descriptor held open here.
        unsafe { libc::flock(std::os::unix::io::AsRawFd::as_raw_fd(f), libc::LOCK_EX) };
        let _ = f.read_to_string(&mut text);
        if mark_says(&text, iface, idx) {
            return (0, String::new());
        }
    }
    let mut buf = request();
    let used = buf.len();
    buf.resize(BUF_LEN, 0);
    let result = send(iface, &mut buf, used).map_err(|e| format!("the ioctl failed ({e})")).and_then(|()| reply_result(&buf));
    match result {
        Ok(0) => {
            let marked = file.as_mut().is_some_and(|f| {
                f.set_len(0).and_then(|()| f.rewind()).and_then(|()| f.write_all(mark_with(&text, iface, idx).as_bytes())).is_ok()
            });
            let note = if marked { "" } else { " (not marked: it may be sent again)" };
            (0, format!("{TAG} {iface}: energy detect off (EDMAC_CFG 0x0130, all fields 0): firmware result 0 (ok), until the driver loads again{note}"))
        }
        Ok(r) => not_off(format!("firmware result {r} ({})", result_name(r))),
        Err(why) => not_off(why),
    }
}

/// moal's private ioctl on `iface`: the buffer in, the driver's answer back in it.
#[cfg(target_os = "linux")]
fn ioctl_send(iface: &str, buf: &mut [u8], used: usize) -> std::io::Result<()> {
    /// moal's `android_wifi_priv_cmd`: a pointer and two ints (12 bytes on the adapter's 32-bit user space).
    #[repr(C)]
    struct PrivCmd {
        buf: *mut u8,
        used_len: libc::c_int,
        total_len: libc::c_int,
    }
    /// `struct ifreq`: the name, then the union whose first word is `ifr_data`; padded past the kernel's size on any
    /// word size (32 B on 32-bit, 40 on 64-bit), which it copies in and back.
    #[repr(C)]
    struct IfReq {
        name: [u8; 16],
        data: *mut PrivCmd,
        _pad: [u8; 24],
    }
    let mut pc = PrivCmd { buf: buf.as_mut_ptr(), used_len: used as libc::c_int, total_len: buf.len() as libc::c_int };
    let mut ifr = IfReq { name: [0; 16], data: &mut pc, _pad: [0; 24] };
    ifr.name[..iface.len()].copy_from_slice(iface.as_bytes());
    // SAFETY: a datagram socket for the ioctl, closed below.
    let s = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if s < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: SIOCDEVPRIVATE + 14 with an ifreq whose data points at `pc`, whose buffer is `buf` (`total_len` bytes,
    // the most the driver copies back); both outlive the call.
    let rc = unsafe { libc::ioctl(s, MLAN_ETH_PRIV as _, &mut ifr as *mut IfReq) };
    let err = std::io::Error::last_os_error();
    // SAFETY: the socket opened above.
    unsafe { libc::close(s) };
    if rc < 0 {
        Err(err)
    } else {
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
fn ioctl_send(_: &str, _: &mut [u8], _: usize) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "moal's private ioctl is Linux's"))
}

/// `ocbmd edmac IFACE`: Some(exit code) when argv asks for it (its line on stdout), else None (the daemon).
pub fn cli(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some("edmac") {
        return None;
    }
    let Some(iface) = args.get(2) else {
        eprintln!("usage: ocbmd edmac IFACE");
        return Some(2);
    };
    let (code, line) = run("", iface, ioctl_send);
    if !line.is_empty() {
        println!("{line}");
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// The request is the bench's, byte for byte (notes/radio24-bench.md E5: `r24t wlan0 -x 3001140000...`).
    #[test]
    fn the_request_is_the_benchs_edmac_cfg_all_zero() {
        let r = request();
        assert_eq!(&r[..15], b"MRVL_CMDhostcmd");
        assert_eq!(hex(&r[15..19]), "14000000", "the host command's length");
        assert_eq!(hex(&r[19..]), "3001140000000000000000000000000000000000");
        assert_eq!(r.len(), 39);
    }

    /// The firmware's answer as moal hands it back (the bench saw `30 81 14 00 .. .. 00 00`), and what is no answer.
    #[test]
    fn the_reply_says_the_firmwares_result_or_that_there_is_none() {
        let reply = |cmd: u16, result: u16| {
            let mut b = request();
            b[19..21].copy_from_slice(&cmd.to_le_bytes());
            b[23..25].copy_from_slice(&7u16.to_le_bytes()); // the sequence mlan stamps
            b[25..27].copy_from_slice(&result.to_le_bytes());
            b.resize(BUF_LEN, 0);
            b
        };
        assert_eq!(reply_result(&reply(0x8130, 0)), Ok(0));
        assert_eq!(reply_result(&reply(0x8130, 2)), Ok(2));
        assert_eq!((result_name(0), result_name(1), result_name(2), result_name(4), result_name(9)), ("ok", "error", "not supported", "busy", "unknown"));
        let mut untouched = request();
        untouched.resize(BUF_LEN, 0);
        assert!(reply_result(&untouched).unwrap_err().contains("command 0x0130"), "the request itself: no answer");
        assert!(reply_result(&reply(0x8131, 0)).is_err(), "another command's answer");
        let mut short = reply(0x8130, 0);
        short[15..19].copy_from_slice(&4u32.to_le_bytes());
        assert!(reply_result(&short).is_err(), "a length under the header's");
        assert!(reply_result(&request()[..20]).is_err(), "a cut buffer");
    }

    #[test]
    fn the_mark_is_one_line_per_interface_at_its_ifindex() {
        assert!(!mark_says("", "wlan0", 5));
        let m = mark_with("", "wlan0", 5);
        assert_eq!(m, "wlan0 5\n");
        assert!(mark_says(&m, "wlan0", 5) && !mark_says(&m, "wlan0", 9) && !mark_says(&m, "sta0", 5));
        let m = mark_with(&mark_with(&m, "sta0", 4), "wlan0", 9);
        assert_eq!(m, "sta0 4\nwlan0 9\n", "a driver loaded again: the interface's new ifindex replaces its old one");
        assert!(!mark_says("wlan0 50\n", "wlan0", 5), "never a prefix");
    }

    /// A scratch adapter: `/proc/mwlan/adapter0/<moal's>`, `/sys/class/net/<each>/ifindex`, `/tmp`.
    fn root(tag: &str, moal: &[&str], ifs: &[(&str, u32)]) -> String {
        let r = format!("/tmp/ocbmd_selftest_edmac_{tag}_{}", std::process::id());
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(format!("{r}/tmp")).unwrap();
        std::fs::create_dir_all(format!("{r}/proc/mwlan/adapter0")).unwrap();
        std::fs::write(format!("{r}/proc/mwlan/adapter0/config"), "drv_mode=3\n").unwrap();
        for m in moal {
            std::fs::create_dir_all(format!("{r}/proc/mwlan/adapter0/{m}")).unwrap();
            std::fs::write(format!("{r}/proc/mwlan/adapter0/{m}/info"), "driver_name = \"wlan\"\n").unwrap();
        }
        for (i, n) in ifs {
            std::fs::create_dir_all(format!("{r}/sys/class/net/{i}")).unwrap();
            std::fs::write(format!("{r}/sys/class/net/{i}/ifindex"), format!("{n}\n")).unwrap();
        }
        r
    }

    /// The firmware answering as the bench's did: 0x8130, result `result`.
    fn answers(result: u16) -> impl FnOnce(&str, &mut [u8], usize) -> std::io::Result<()> {
        move |_, b: &mut [u8], used| {
            assert_eq!(used, 39, "the request's own length");
            assert_eq!(hex(&b[19..39]), "3001140000000000000000000000000000000000", "the bench's bytes");
            b[19..21].copy_from_slice(&EDMAC_CFG_RESP.to_le_bytes());
            b[25..27].copy_from_slice(&result.to_le_bytes());
            Ok(())
        }
    }

    /// Sent once per interface per driver load, the firmware's result said; a reload (a new ifindex) sends it again.
    #[test]
    fn it_is_sent_once_per_interface_per_driver_load_and_its_result_said() {
        let r = root("once", &["wlan0", "sta0"], &[("wlan0", 5), ("sta0", 4)]);
        let (code, line) = run(&r, "wlan0", answers(0));
        assert_eq!(code, 0);
        assert_eq!(line, "2.4 GHz fix: wlan0: energy detect off (EDMAC_CFG 0x0130, all fields 0): firmware result 0 (ok), until the driver loads again");
        assert_eq!(std::fs::read_to_string(format!("{r}{MARK}")).unwrap(), "wlan0 5\n");
        let never = |_: &str, _: &mut [u8], _: usize| -> std::io::Result<()> { panic!("sent twice on one load") };
        assert_eq!(run(&r, "wlan0", never), (0, String::new()), "the same load: nothing sent, nothing said");
        let (code, line) = run(&r, "sta0", answers(0));
        assert!(code == 0 && line.contains("sta0: energy detect off"), "{line}");
        assert_eq!(std::fs::read_to_string(format!("{r}{MARK}")).unwrap(), "wlan0 5\nsta0 4\n", "each interface its own");
        std::fs::write(format!("{r}/sys/class/net/wlan0/ifindex"), "11\n").unwrap(); // the driver loaded again
        let (code, line) = run(&r, "wlan0", answers(0));
        assert!(code == 0 && line.contains("firmware result 0"), "{line}");
        assert_eq!(std::fs::read_to_string(format!("{r}{MARK}")).unwrap(), "sta0 4\nwlan0 11\n");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// A refusal, a driver that does not answer, or no ioctl: said, non-fatal (exit 1), nothing marked, so the next
    /// start tries again. Not moal's interface, or no such name: nothing sent at all.
    #[test]
    fn a_failure_is_said_and_not_marked_and_other_drivers_get_nothing() {
        let r = root("fail", &["wlan0"], &[("wlan0", 5), ("eth0", 2)]);
        let (code, line) = run(&r, "wlan0", answers(2));
        assert_eq!(code, 1);
        assert_eq!(line, "2.4 GHz fix: wlan0: energy detect NOT off (EDMAC_CFG 0x0130): firmware result 2 (not supported); non-fatal, 2.4 GHz as the firmware has it");
        let silent = |_: &str, _: &mut [u8], _: usize| Ok(());
        let (code, line) = run(&r, "wlan0", silent);
        assert!(code == 1 && line.contains("no EDMAC_CFG answer in the reply"), "{line}");
        let refused = |_: &str, _: &mut [u8], _: usize| Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP));
        let (code, line) = run(&r, "wlan0", refused);
        assert!(code == 1 && line.contains("the ioctl failed") && line.ends_with("non-fatal, 2.4 GHz as the firmware has it"), "{line}");
        assert_eq!(std::fs::read_to_string(format!("{r}{MARK}")).unwrap_or_default(), "", "nothing marked: tried again later");
        let never = |_: &str, _: &mut [u8], _: usize| -> std::io::Result<()> { panic!("sent to another driver") };
        let (code, line) = run(&r, "eth0", never);
        assert!(code == 3 && line.contains("not NXP's moal driver"), "{line}");
        let (code, _) = run(&r, "../wlan0", never);
        assert_eq!(code, 2, "a name with a slash is no interface");
        let (code, _) = run(&r, "", never);
        assert_eq!(code, 2);
        std::fs::create_dir_all(format!("{r}/sys/class/net/adapter0")).unwrap();
        std::fs::write(format!("{r}/sys/class/net/adapter0/ifindex"), "3\n").unwrap();
        let (code, _) = run(&r, "adapter0", never);
        assert_eq!(code, 3, "moal's adapter directory is no interface of it");
        // The mark that cannot be opened stops nothing (a directory in its place): sent, said unmarked.
        let _ = std::fs::remove_file(format!("{r}{MARK}"));
        std::fs::create_dir_all(format!("{r}{MARK}")).unwrap();
        let (code, line) = run(&r, "wlan0", answers(0));
        assert!(code == 0 && line.ends_with("(not marked: it may be sent again)"), "{line}");
        std::fs::remove_dir(format!("{r}{MARK}")).unwrap();
        std::fs::remove_dir_all(format!("{r}/sys/class/net/wlan0")).unwrap();
        let (code, line) = run(&r, "wlan0", never);
        assert!(code == 1 && line.contains("no such interface"), "{line}");
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn the_tool_run_is_asked_by_name_only() {
        assert_eq!(cli(&["ocbmd".into()]), None);
        assert_eq!(cli(&["ocbmd".into(), "wpa".into()]), None);
        assert_eq!(cli(&["ocbmd".into(), "edmac".into()]), Some(2), "no interface: usage");
    }

    /// On this host: the ioctl exists on Linux only; elsewhere it says so (and nothing is marked).
    #[test]
    #[cfg(not(target_os = "linux"))]
    fn off_linux_the_ioctl_says_it_is_not_there() {
        let r = root("host", &["wlan0"], &[("wlan0", 5)]);
        let (code, line) = run(&r, "wlan0", ioctl_send);
        assert!(code == 1 && line.contains("the ioctl failed"), "{line}");
        let _ = std::fs::remove_dir_all(&r);
    }
}
