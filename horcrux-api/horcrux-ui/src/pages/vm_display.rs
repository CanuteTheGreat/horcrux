//! Per-VM display settings (protocol, video card, sound card), shared by the
//! Create VM form and the console page's "Display settings" panel.
use horcrux_common::{DisplayProtocol, SoundDevice, VideoDevice, VmDisplay};
use leptos::*;

fn parse<T: serde::de::DeserializeOwned>(v: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(v.to_string())).ok()
}

fn wire<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Three selects bound to `display`. A sound card can be added with any
/// display; only SPICE carries its audio to Horcrux's console, so other
/// displays get a (non-blocking) warning.
#[component]
pub fn DisplaySettingsFields(display: RwSignal<VmDisplay>) -> impl IntoView {
    let protocols = [
        (DisplayProtocol::Vnc, "VNC (browser console via noVNC)"),
        (
            DisplayProtocol::Spice,
            "SPICE (remote-viewer: audio, clipboard, USB redirection)",
        ),
        (
            DisplayProtocol::None,
            "None (headless, serial console only)",
        ),
    ];
    let videos = [
        (VideoDevice::Std, "Standard VGA"),
        (VideoDevice::Virtio, "virtio-gpu"),
        (VideoDevice::Qxl, "QXL (best with SPICE, x86 only)"),
        (VideoDevice::None, "None"),
    ];
    let sounds = [
        (SoundDevice::None, "None"),
        (SoundDevice::IntelHda, "Intel HDA (ich6)"),
        (SoundDevice::Ich9IntelHda, "Intel HDA (ich9)"),
        (SoundDevice::Ac97, "AC97"),
    ];
    view! {
        <div class="form-group">
            <label for="disp-protocol">"Display"</label>
            <select id="disp-protocol" on:change=move |ev| {
                if let Some(p) = parse::<DisplayProtocol>(&event_target_value(&ev)) {
                    display.update(|d| {
                        d.protocol = p;
                        if p == DisplayProtocol::None {
                            d.video = VideoDevice::None;
                        } else if d.video == VideoDevice::None {
                            d.video = VideoDevice::Std;
                        }
                    });
                }
            }>
                {protocols.into_iter().map(|(p, label)| view! {
                    <option value=wire(&p) selected=move || display.get().protocol == p>{label}</option>
                }).collect_view()}
            </select>
        </div>
        <div class="form-group">
            <label for="disp-video">"Video card"</label>
            <select id="disp-video" on:change=move |ev| {
                if let Some(v) = parse::<VideoDevice>(&event_target_value(&ev)) {
                    display.update(|d| d.video = v);
                }
            }>
                {videos.into_iter().map(|(v, label)| view! {
                    <option value=wire(&v) selected=move || display.get().video == v>{label}</option>
                }).collect_view()}
            </select>
        </div>
        <div class="form-group">
            <label for="disp-sound">"Sound card"</label>
            <select id="disp-sound"
                on:change=move |ev| {
                    if let Some(s) = parse::<SoundDevice>(&event_target_value(&ev)) {
                        display.update(|d| d.sound = s);
                    }
                }>
                {sounds.into_iter().map(|(s, label)| view! {
                    <option value=wire(&s) selected=move || display.get().sound == s>{label}</option>
                }).collect_view()}
            </select>
            {move || {
                let d = display.get();
                (d.sound != SoundDevice::None && d.protocol != DisplayProtocol::Spice).then(|| view! {
                    <p class="form-help warning" id="disp-sound-warning">
                        "Horcrux's console only carries audio over SPICE: with this display the sound card exists in the guest, but you won't hear it in the console. Use SPICE, or RDP or another remote-access tool inside the guest, to get the audio."
                    </p>
                })
            }}
        </div>
        <div class="form-group">
            <label>
                <input id="disp-relative-mouse" type="checkbox"
                    prop:checked=move || display.get().relative_mouse
                    on:change=move |ev| {
                        let on = event_target_checked(&ev);
                        display.update(|d| d.relative_mouse = on);
                    }/>
                " Relative mouse only (no USB tablet; for old guests without USB support)"
            </label>
        </div>
        <div class="form-group">
            <label for="disp-keyboard-layout">"Keyboard layout"</label>
            <input id="disp-keyboard-layout" type="text" placeholder="en-us"
                prop:value=move || display.get().keyboard_layout.unwrap_or_default()
                on:input=move |ev| {
                    let v = event_target_value(&ev).trim().to_lowercase();
                    display.update(|d| d.keyboard_layout = if v.is_empty() { None } else { Some(v) });
                }/>
            <p class="form-help">
                "QEMU keymap name (en-us, en-gb, de, de-ch, fr, es, it, sv, ...). Match the layout the guest OS uses: the console's Paste types the text as key presses and the VM turns each one into the key of this layout. Blank = en-us. Applies at the next start."
            </p>
        </div>
        {move || (display.get().protocol == DisplayProtocol::Vnc).then(|| view! {
            <div class="form-group">
                <label>
                    <input id="disp-clipboard-agent" type="checkbox"
                        prop:checked=move || display.get().clipboard_agent
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            display.update(|d| d.clipboard_agent = on);
                        }/>
                    " Clipboard agent channel (lets the console set the guest's clipboard)"
                </label>
                <p class="form-help" id="disp-clipboard-agent-help">
                    "Needs an agent inside the guest: spice-vdagent on Linux, or the SPICE guest tools / virtio-win guest tools on Windows. Without it, Paste still works: it types the text as key presses, including in BIOS, boot loader, installer and disk-unlock prompts."
                </p>
            </div>
        })}
        <div class="form-group">
            <label>
                <input id="disp-record-console" type="checkbox"
                    prop:checked=move || display.get().record_console
                    on:change=move |ev| {
                        let on = event_target_checked(&ev);
                        display.update(|d| d.record_console = on);
                    }/>
                " Record Horcrux Console sessions"
            </label>
            <p class="form-help" id="disp-record-console-help">
                "Every viewer of this VM sees a REC mark while the session is recorded. Recordings are audited, listed under System > Horcrux Console (Sys.Audit to watch, Sys.Modify to delete) and removed after the node's retention time. Applies to new sessions."
            </p>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_values_are_the_api_wire_names() {
        assert_eq!(wire(&SoundDevice::Ich9IntelHda), "ich9-intel-hda");
        assert_eq!(wire(&DisplayProtocol::Spice), "spice");
        assert_eq!(parse::<VideoDevice>("qxl"), Some(VideoDevice::Qxl));
        assert_eq!(parse::<SoundDevice>("ac97"), Some(SoundDevice::Ac97));
    }
}
