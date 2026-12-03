//! Message type constants for the MKS protocol (big-endian wire order).
//! See docs/protocol-mks.md.

/// Server message type byte.
pub mod server {
    pub const FRAMEBUFFER_UPDATE: u8 = 0;
    pub const SET_COLOR_MAP: u8 = 1;
    pub const RING_BELL: u8 = 2;
    pub const SERVER_CUT_TEXT: u8 = 3;
    pub const VMW: u8 = 127;

    /// VMW server message subtypes.
    pub mod vmw {
        pub const SERVER_CAPS: u8 = 0;
        pub const AUDIO: u8 = 3;
        pub const HEARTBEAT: u8 = 4;
        pub const SET_RECONNECT_TOKEN: u8 = 6;
        pub const SESSION_CLOSE: u8 = 7;
        pub const AUDIO_MIXER: u8 = 8;
        pub const UNIFIED_CAPS: u8 = 10;
        pub const AUDIO_DATA_MULTI: u8 = 14;
        pub const AUDIO_MIXER_MULTI: u8 = 16;
    }
}

/// Client message type byte.
pub mod client {
    pub const CLIENT_ENCODINGS: u8 = 2;
    pub const FB_UPDATE_REQUEST: u8 = 3;
    pub const KEY_EVENT: u8 = 4;
    pub const POINTER_EVENT: u8 = 5;
    pub const CLIENT_CUT_TEXT: u8 = 6;
    pub const VMW: u8 = 127;

    /// VMW client message subtypes.
    pub mod vmw {
        pub const KEY_EVENT: u8 = 0;
        pub const POINTER_EVENT2: u8 = 2;
        pub const CLIENT_CAPS: u8 = 3;
        pub const ACK: u8 = 4;
        pub const KEY_EVENT2: u8 = 6;
        pub const SESSION_CLOSE: u8 = 12;
        pub const TOUCH: u8 = 13;
        pub const REQUEST_STREAM_STATE: u8 = 15;
        pub const KEYBOARD_LED_STATE: u8 = 16;
        pub const UNIFIED_CAPS: u8 = 17;
    }
}

/// Rectangle encodings.
pub mod enc {
    pub const RAW: i32 = 0;
    pub const COPY_RECT: i32 = 1;
    pub const DESKTOP_SIZE: i32 = -223;
    pub const TIGHT_PNG: i32 = -260;
    pub const TIGHT_JPEG_QUALITY_10: i32 = -23;
    pub const VMW_DEFINE_CURSOR: i32 = 1464686180;
    pub const VMW_CURSOR_STATE: i32 = 1464686181;
    pub const VMW_CURSOR_POSITION: i32 = 1464686182;
    pub const VMW_TYPEMATIC_INFO: i32 = 1464686183;
    pub const VMW_LED_STATE: i32 = 1464686184;
    pub const VMW_SERVER_CAPS: i32 = 1464686202;
    pub const VMW_SERVER_PUSH2: i32 = 1464686203;
    pub const VMW_FRAME_STAMP: i32 = 1464686204;
}

/// Tight subencodings (high nibble).
pub mod sub_enc {
    pub const FILL: u8 = 128;
    pub const JPEG: u8 = 144;
    pub const PNG: u8 = 160;
    pub const DIFF_JPEG: u8 = 176;
    pub const MASK: u8 = 240;
}

/// Server capability bits (VMW ServerCaps / unified caps).
pub mod server_caps {
    pub const KEY_EVENT: u32 = 2;
    pub const CLIENT_CAPS: u32 = 8;
    pub const UPDATE_ACK: u32 = 32;
    pub const REQUEST_RESOLUTION: u32 = 128;
    pub const KEY_EVENT2_UNICODE: u32 = 256;
    pub const KEY_EVENT2_JS_KEY_CODE: u32 = 512;
    pub const AUDIO_ACK: u32 = 1024;
    pub const MULTI_MON: u32 = 4096;
    pub const UPDATE_CACHE_INFO: u32 = 8192;
    pub const DISABLE_COPY_UI: u32 = 16384;
    pub const DISABLE_PASTE_UI: u32 = 32768;
    pub const HEARTBEAT: u32 = 65536;
    pub const SESSION_CLOSE: u32 = 131072;
    pub const MKS_VCHAN_CLIPBOARD: u32 = 262144;
    pub const REQUEST_STREAM_STATE: u32 = 4194304;
    pub const KEYBOARD_LED_STATE_SYNC: u32 = 16777216;
}

/// Ctrl+Alt+Del vscan sequence (Ctrl=29, Alt=56, Del=339 extended).
pub fn key_vscan_cad() -> [u16; 3] {
    [29, 56, 339]
}

/// Client capability bits (VMW unified caps from client).
pub mod client_caps {
    pub const MOUSE_MODE: u32 = 1;
    pub const AUDIO_OPUS: u32 = 16;
    pub const HEARTBEAT: u32 = 256;
    pub const AUDIO_ACK: u32 = 4096;
    pub const SET_RECONNECT_TOKEN: u32 = 16384;
    pub const SESSION_CLOSE: u32 = 32768;
    pub const USE_MKS_VCHAN_CLIPBOARD: u32 = 65536;
    pub const USE_AUDIO_MIXER: u32 = 131072;
    pub const NAKED_OPUS: u32 = 262144;
    pub const AUDIO_INCREMENTAL: u32 = 524288;
    pub const OPUS_AUDIO_CLIPS: u32 = 1048576;
    pub const VIEW: u32 = 67108864;
    pub const BASE: u32 = AUDIO_OPUS
        | NAKED_OPUS
        | AUDIO_ACK
        | SET_RECONNECT_TOKEN
        | SESSION_CLOSE
        | USE_AUDIO_MIXER
        | AUDIO_INCREMENTAL
        | VIEW;
    pub const DECODER_BASE: u32 = 1_048_576 | 65536 | 262144 | 131072;
}
