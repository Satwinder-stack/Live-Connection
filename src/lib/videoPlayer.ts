// Decodes Connected's H.264 stream with WebCodecs (GPU-accelerated in WebView2) and draws it
// to a canvas. Each message is: 17-byte header (see crates/proto VideoFrameHeader) + Annex-B data.

const HEADER = 17;

export interface ParsedFrame {
  keyframe: boolean;
  width: number;
  height: number;
  timestampUs: number;
  data: Uint8Array;
}

export function parseFrame(buf: ArrayBuffer): ParsedFrame | null {
  if (buf.byteLength < HEADER) return null;
  const v = new DataView(buf);
  const len = v.getUint32(0, true);
  if (HEADER + len > buf.byteLength) return null;
  return {
    keyframe: v.getUint8(4) === 1,
    width: v.getUint16(5, true),
    height: v.getUint16(7, true),
    timestampUs: Number(v.getBigUint64(9, true)),
    data: new Uint8Array(buf, HEADER, len),
  };
}

/** WebCodecs codec string ("avc1.PPCCLL") from the SPS in an Annex-B keyframe. */
export function avcCodecString(data: Uint8Array): string | null {
  for (let i = 0; i + 6 < data.length; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === 7) {
      const hex = (n: number) => n.toString(16).padStart(2, "0").toUpperCase();
      return `avc1.${hex(data[i + 4])}${hex(data[i + 5])}${hex(data[i + 6])}`;
    }
  }
  return null;
}

export class VideoPlayer {
  private decoder: VideoDecoder | null = null;
  private configuredFor = "";
  private configuredCodec = "";
  private needKeyframe = true;
  private lastKeyRequest = 0;
  private ctx: CanvasRenderingContext2D;
  framesDrawn = 0;
  lastError: string | null = null;

  constructor(
    private canvas: HTMLCanvasElement,
    private requestKeyframe: () => void,
    private onSize: (w: number, h: number) => void,
  ) {
    const ctx = canvas.getContext("2d", { alpha: false, desynchronized: true });
    if (!ctx) throw new Error("Canvas 2D is not available");
    this.ctx = ctx;
  }

  static supported(): boolean {
    return typeof VideoDecoder !== "undefined";
  }

  private askForKeyframe() {
    const now = performance.now();
    if (now - this.lastKeyRequest > 500) {
      this.lastKeyRequest = now;
      this.requestKeyframe();
    }
  }

  private reset(reason: string) {
    this.lastError = reason;
    try {
      this.decoder?.close();
    } catch {
      /* already closed */
    }
    this.decoder = null;
    this.configuredFor = "";
    this.configuredCodec = "";
    this.needKeyframe = true;
    this.askForKeyframe();
  }

  private configure(f: ParsedFrame): boolean {
    const codec = avcCodecString(f.data);
    if (!codec) {
      this.reset("Keyframe without stream parameters");
      return false;
    }
    try {
      this.decoder?.close();
    } catch {
      /* ignore */
    }
    this.decoder = new VideoDecoder({
      output: (frame) => this.draw(frame),
      error: (e) => this.reset(`Video decoder error: ${e.message}`),
    });
    // No `description`: WebCodecs then expects Annex-B, which is what the host sends.
    this.decoder.configure({
      codec,
      codedWidth: f.width,
      codedHeight: f.height,
      optimizeForLatency: true,
      hardwareAcceleration: "no-preference",
    });
    this.configuredFor = `${f.width}x${f.height}`;
    this.configuredCodec = codec;
    this.canvas.width = f.width;
    this.canvas.height = f.height;
    this.onSize(f.width, f.height);
    return true;
  }

  private draw(frame: VideoFrame) {
    this.ctx.drawImage(frame, 0, 0, this.canvas.width, this.canvas.height);
    frame.close();
    this.framesDrawn++;
    this.lastError = null;
  }

  push(buf: ArrayBuffer) {
    const f = parseFrame(buf);
    if (!f) return;
    const dims = `${f.width}x${f.height}`;
    // The host may switch encoders mid-stream (e.g. hardware to software); the keyframe that
    // follows can carry a different profile or level, which needs a fresh configuration.
    const codecChanged = f.keyframe && this.decoder !== null && avcCodecString(f.data) !== this.configuredCodec;
    if (!this.decoder || this.decoder.state === "closed" || dims !== this.configuredFor || codecChanged) {
      if (!f.keyframe) {
        this.askForKeyframe();
        return;
      }
      if (!this.configure(f)) return;
    }
    if (this.needKeyframe) {
      if (!f.keyframe) {
        this.askForKeyframe();
        return;
      }
      this.needKeyframe = false;
    }
    // A backed-up decoder means we are falling behind: drop and resync on the next keyframe.
    if (this.decoder!.decodeQueueSize > 8) {
      this.reset("Video fell behind; resynchronising");
      return;
    }
    try {
      this.decoder!.decode(
        new EncodedVideoChunk({ type: f.keyframe ? "key" : "delta", timestamp: f.timestampUs, data: f.data }),
      );
    } catch (e) {
      this.reset(String(e));
    }
  }

  close() {
    try {
      this.decoder?.close();
    } catch {
      /* ignore */
    }
    this.decoder = null;
  }
}
