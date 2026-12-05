import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { RegionCropper } from "./components/RegionCropper";
import type { RegionOverlayPayload } from "./types";

export function OverlayApp() {
  const [payload, setPayload] = useState<RegionOverlayPayload | null>(null);

  useEffect(() => {
    void invoke<RegionOverlayPayload | null>("get_pending_overlay").then(
      (res) => {
        if (!res) {
          void invoke("close_overlay");
        } else {
          setPayload(res);
        }
      }
    );
  }, []);

  if (!payload) {
    return <div className="cropper-overlay" />;
  }

  return (
    <RegionCropper
      snapshot={payload.snapshot}
      onCancel={() => void invoke("close_overlay", { cancelled: true })}
      onConfirm={(rect) => {
        void invoke("close_overlay", { cancelled: false }).then(() =>
          invoke("crop_and_ocr", {
            snapshotB64: payload.snapshot.image_b64,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            mode: payload.mode ?? null,
          })
        );
      }}
    />
  );
}
