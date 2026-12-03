# MKS-over-WebSocket wire grammar

Reference mined from the ESXi host client WMKS bundle (`scripts/main.js`, WMKS.VNCDecoder).
All multi-byte integers are big-endian (network order): `(b0<<8)+b1`, `(b0<<24)+…`.

## Handshake

The first server message is either 12 bytes (`RFB 003.008\n`) or a 24-byte ServerInit.

- 12-byte path: reply `RFB 003.008\n`; server sends security-types byte N followed by
  N type bytes; choose type 1 (None) and send it; server replies u32 result
  (0 ok → send ClientInit `[1]`; 1 = length-prefixed failure string; 2 too many attempts).
  Then ServerInit.
- 24-byte path (WebMKS): ServerInit directly.

## ServerInit (24 bytes + name)

```
u16 width; u16 height; u8 bpp; u8 depth; u8 big_endian; u8 true_color;
u16 red_max; u16 green_max; u16 blue_max;
u8 red_shift; u8 green_shift; u8 blue_shift; 3 padding bytes; u32 name_len;
name_len bytes of name after the fixed 24-byte header
```
The client accepts 32bpp/24-bit-depth little-endian true color. Raw pixel channel shifts determine RGB versus BGR byte order; decoded framebuffer memory is always RGBA with opaque alpha.

## Server → client messages

Type byte, then:
- `0` FramebufferUpdate: 2 skipped bytes, u16 rect count, then rects.
- `1` SetColorMapEntries: skip 3, u16 count, `6*count` bytes.
- `2` RingBell: nothing.
- `3` ServerCutText: skip 3, u32 len, text.
- `127` VMW message: u8 subtype, u16 len, payload of len-4 bytes:
  - `0` ServerCaps: u32 caps bits (see below)
  - `3` Audio: 8×u32 header + PCM payload
  - `4` Heartbeat: u16 sequence
  - `6` SetReconnectToken: string
  - `7` SessionClose: u32 reason
  - `8` AudioMixer: 4×u32 (channelId, msgType, data, flags)
  - `10` UnifiedCapsFromServer: 3×u32 (a, b, c): a==1 → server caps in c; a==5 → encoder caps (b,c)
  - `14` AudioDataIDMulti: 8×u32 + u8 audioDeviceId + payload
  - `16` AudioMixerIDMulti: 5×u32
  - unknown subtype: gobble `len-4` bytes

Rect: `i16 x, i16 y, i16 w, i16 h, i32 encoding`, then per encoding:
- `0` Raw: `w*h*4` BGRA bytes.
- `1` CopyRect: u16 srcX, u16 srcY.
- `-223` DesktopSize: new dimensions are the rectangle header's width and height; no body (RFC 6143 section 7.8.2).
- `-260` TightPNG: u8 subEncoding (masked with 0xF0):
  - `128` Fill: 3 bytes RGB; `255` alpha.
  - `144` JPEG, `160` PNG, `176` DiffJPEG (diffcomp stream against last JPEG):
    varint length (u8; if high bit set: 2 bytes = lo|((b&0x7F)<<7); if that high bit too:
    3 bytes + (b<<14)), then that many bytes of image data (PNG/JPEG), drawn at x,y.
- `1464686180` VMWDefineCursor: u16 len + cursor data.
- `1464686181` VMWCursorState: 2 bytes.
- `1464686182` VMWCursorPosition: nothing.
- `1464686183` VMWTypematicInfo: 10 bytes.
- `1464686184` VMWLEDState: 4 bytes.
- `1464686204` VMWFrameStamp: 8 bytes.
- `1464686202` VMWServerCaps: rect-carried caps.
- `1464686207` UpdateCache: 5 bytes + ops (cache optimization; ignore when not negotiated).
- others: WMKS fails the connection; we do not advertise encodings we cannot decode.

## Server caps bits (u32)

```
2 keyEvent, 8 clientCaps, 32 updateAck, 128 requestResolution,
256 keyEvent2Unicode, 512 keyEvent2JSKeyCode, 1024 audioAck, 4096 multiMon,
8192 updateCacheInfo, 16384 disableCopyUI, 32768 disablePasteUI,
65536 heartbeat, 131072 sessionClose, 262144 MKSVChanClipboard,
4194304 requestStreamState, 16777216 keyboardLEDStateSync
```

## Client → server messages

- `2` ClientEncodings: u8 0, u16 count, count× i32 encoding ids. Order sent by WMKS:
  CopyRect, TightPNG, DesktopSize, DefineCursor, CursorState, CursorPosition,
  TypematicInfo, LEDState, ServerPush2, ServerCaps, TightJpegQuality10,
  FrameStamp, UpdateCache.
- `3` FBUpdateRequest: u8 incremental, i16 x, y, w, h (0,0,fbW,fbH).
- `5` PointerEvent (legacy): u8 buttons, i16 x, i16 y.
- `4` KeyEvent (legacy): u8 down, 2 pad, u32 keysym.
- `6` ClientCutText: skip 3, u32 len, text.
- `127` VMW client message: u8 subtype, u16 len, payload:
  - `0` VMWKeyEvent (vscan): u16 vscan, u8 down, u8 0 (len 8)
  - `2` VMWPointerEvent2: u8 absolute(1)/relative(0), i32 x, i32 y, i32 buttons, u8 0, u8 0 (len 19)
    (wheel: buttons field 0, then wheel deltas in the two trailing bytes)
  - `6` VMWKeyEvent2 (unicode): u32 unicode codepoint, u8 down, u8 0 (len 10)
  - `4` VMWAck: u8 0, u8 0, u16 frames*10 (len 8)
  - `12` VMWSessionClose (len 8)
  - `15` VMWRequestStreamState
  - `16` KeyboardLEDState: u8 scroll, u8 num, u8 caps (len 7)
  - `17` UnifiedCapsFromClient: u32 2 → then u64 clientCaps; u32 3 → u32 0, u32 decoderCaps (len 16)
- Client caps bits: 256 heartbeat, 4096 audioAck, 16384 setReconnectToken,
  32768 sessionClose, 65536 MKSVChanClipboard, 131072 audioMixer, 1048576 opusClips,
  1 mouseMode, 16 audioOpus, 262144 nakedOpus, 524288 audioIncremental, 67108864 view.

## Audio message header (subtype 3, len 36)

u32 length; u32 sampleRate; u32 numChannels; u32 sampleSize; u32 containerSize;
u32 audioTimestampLo; u32 audioTimestampHi; u32 flags; then `length` bytes PCM.
Multi variant inserts u8 audioDeviceId before payload (len 36, read 33 + payload). The device ID is the last byte of that 33-byte header, not a separate read after it.

Tight decoding receives the complete subencoding byte, varint and image data. PNG/JPEG dimensions must match the rectangle; decoded pixels are converted to RGBA. Successful JPEG and diff-JPEG images replace the previous encoded JPEG history.

WebSocket message boundaries do not delimit MKS messages. The buffered reader assembles fragmented headers and payloads while preserving excess bytes for the next message. Session shutdown cancels connect, handshake and partial-message reads.

## CAD

`sendCAD` = vscan keys down/up: Ctrl(29), Alt(56), Del(339 via keypad path).
