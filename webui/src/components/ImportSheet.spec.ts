import { flushPromises, mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";

import * as api from "../api";
import { setLocale, t } from "../i18n";
import type { ImportPreview } from "../types";
import ImportSheet from "./ImportSheet.vue";

vi.mock("../api", () => ({
  previewImport: vi.fn(),
  runImport: vi.fn(),
}));

beforeEach(() => setLocale("en"));

const preview: ImportPreview = {
  torrents: [
    {
      name: "Imported One",
      info_hash: "aa",
      total_bytes: 1024,
      label: "movies",
      already_present: false,
      save_path: "/data",
      trackers: [],
    },
    {
      name: "Imported Two",
      info_hash: "bb",
      total_bytes: 2048,
      label: "",
      already_present: true,
      save_path: "/data",
      trackers: [],
    },
  ],
  labels: ["movies"],
  warnings: ["one warning"],
  present: 1,
};

function factory() {
  return mount(ImportSheet, { global: { stubs: { teleport: true } } });
}

describe("ImportSheet", () => {
  it("previews the source and preselects only the missing torrents", async () => {
    vi.mocked(api.previewImport).mockResolvedValue(preview);
    const wrapper = factory();

    await wrapper.get(".import-source input").setValue("/srv/deluge/state");
    await wrapper.findAll(".import-actions .action")[0].trigger("click");
    await flushPromises();

    expect(api.previewImport).toHaveBeenCalledWith({
      source: "deluge",
      state_dir: "/srv/deluge/state",
      config_dir: "/var/lib/deluged/config",
    });
    expect(wrapper.text()).toContain("Imported One");
    const boxes = wrapper.findAll(".import-list input");
    expect((boxes[0].element as HTMLInputElement).checked).toBe(true);
    expect((boxes[1].element as HTMLInputElement).checked).toBe(false);
    expect(wrapper.text()).toContain("one warning");
  });

  it("imports the selection paused and shows the counts", async () => {
    vi.mocked(api.previewImport).mockResolvedValue(preview);
    vi.mocked(api.runImport).mockResolvedValue({
      outcomes: [],
      added: 1,
      skipped: 0,
      failed: 0,
      warnings: [],
      labels_created: 0,
    });
    const wrapper = factory();

    await wrapper.findAll(".import-actions .action")[0].trigger("click");
    await flushPromises();
    await wrapper.findAll(".import-actions .action")[1].trigger("click");
    await flushPromises();

    expect(api.runImport).toHaveBeenCalledWith({
      source: "deluge",
      state_dir: "/var/lib/deluged/config/state",
      config_dir: "/var/lib/deluged/config",
      info_hashes: ["aa"],
      labels_only: false,
    });
    expect(wrapper.emitted("done")?.[0]).toEqual([{ added: 1, labels: 0 }]);
    expect(wrapper.text()).toContain(
      t("import.result", { added: 1, skipped: 0, failed: 0 }),
    );
  });

  it("can import only the labels", async () => {
    vi.mocked(api.runImport).mockResolvedValue({
      outcomes: [],
      added: 0,
      skipped: 0,
      failed: 0,
      warnings: [],
      labels_created: 2,
    });
    const wrapper = factory();

    await wrapper.findAll(".import-actions .action")[2].trigger("click");
    await flushPromises();

    expect(api.runImport).toHaveBeenCalledWith(
      expect.objectContaining({ labels_only: true, info_hashes: [] }),
    );
    expect(wrapper.text()).toContain(t("import.labelsCreated", { count: 2 }));
    expect(wrapper.emitted("done")?.[0]).toEqual([{ added: 0, labels: 2 }]);
  });

  it("shows a failed preview", async () => {
    vi.mocked(api.previewImport).mockRejectedValue(new Error("no such dir"));
    const wrapper = factory();

    await wrapper.findAll(".import-actions .action")[0].trigger("click");
    await flushPromises();

    expect(wrapper.get(".error-banner").text()).toContain("no such dir");
  });

  it("shows a failed import", async () => {
    vi.mocked(api.previewImport).mockResolvedValue(preview);
    vi.mocked(api.runImport).mockRejectedValue(new Error("state dir is locked"));
    const wrapper = factory();

    await wrapper.findAll(".import-actions .action")[0].trigger("click");
    await flushPromises();
    await wrapper.findAll(".import-actions .action")[1].trigger("click");
    await flushPromises();

    expect(wrapper.get(".error-banner").text()).toContain("state dir is locked");
    expect(wrapper.emitted("done")).toBeUndefined();
  });
});
