import { mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { setLocale, t } from "../i18n";
import type { SearchHit } from "../types";
import SearchSheet from "./SearchSheet.vue";

const searchIndexers = vi.fn();
const addSearchHit = vi.fn();

vi.mock("../api", () => ({
  searchIndexers: (...args: unknown[]) => searchIndexers(...args),
  addSearchHit: (...args: unknown[]) => addSearchHit(...args),
}));

const hit: SearchHit = {
  provider: "internet-archive",
  title: "Some Release",
  size_bytes: 2_048,
  seeds: 3,
  peers: 7,
  magnet: "",
  torrent_url: "https://archive.org/download/x/x.torrent",
  details_url: "https://archive.org/details/x",
};

beforeEach(() => {
  setLocale("en");
  searchIndexers.mockReset();
  addSearchHit.mockReset();
});

function factory(overrides: Record<string, unknown> = {}) {
  return mount(SearchSheet, {
    props: { canWrite: true, ...overrides },
    global: { stubs: { teleport: true } },
  });
}

describe("SearchSheet", () => {
  it("lists the hits with size and swarm counts", async () => {
    searchIndexers.mockResolvedValue({ hits: [hit], errors: [], limit: 10 });
    const wrapper = factory();

    await wrapper.get(".search-bar input").setValue("some");
    await wrapper.get(".search-bar .action").trigger("click");
    await vi.waitFor(() => expect(wrapper.find(".search-list").exists()).toBe(true));

    const text = wrapper.text();
    expect(text).toContain("Some Release");
    expect(text).toContain("internet-archive");
    expect(text).toContain("2.00 KiB");
    expect(text).toContain(t("search.seeds", { seeds: 3, peers: 7 }));
  });

  it("adds a hit and reports it", async () => {
    searchIndexers.mockResolvedValue({ hits: [hit], errors: [], limit: 10 });
    addSearchHit.mockResolvedValue({ id: "1" });
    const wrapper = factory();

    await wrapper.get(".search-bar input").setValue("some");
    await wrapper.get(".search-bar .action").trigger("click");
    await vi.waitFor(() => expect(wrapper.find(".search-list").exists()).toBe(true));
    await wrapper.get(".search-actions .action.primary").trigger("click");

    await vi.waitFor(() => expect(wrapper.emitted("added")).toBeTruthy());
    expect(addSearchHit).toHaveBeenCalledWith(hit);
    expect(wrapper.emitted("added")?.[0]).toEqual([hit.title]);
  });

  it("surfaces a failing provider without dropping the hits", async () => {
    searchIndexers.mockResolvedValue({
      hits: [hit],
      errors: ["other: timeout"],
      limit: 10,
    });
    const wrapper = factory();

    await wrapper.get(".search-bar input").setValue("some");
    await wrapper.get(".search-bar .action").trigger("click");
    await vi.waitFor(() => expect(wrapper.find(".search-list").exists()).toBe(true));

    expect(wrapper.text()).toContain("other: timeout");
  });

  it("refuses to search an empty query", async () => {
    const wrapper = factory();
    await wrapper.get(".search-bar .action").trigger("click");

    expect(searchIndexers).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain(t("search.needQuery"));
  });
});
