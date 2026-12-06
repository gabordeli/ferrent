<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from "vue";

import * as api from "../api";
import { trapFocus } from "../focus";
import { formatBytes } from "../format";
import { t } from "../i18n";
import type { SearchHit } from "../types";

defineProps<{ canWrite: boolean }>();
const emit = defineEmits<{
  close: [];
  /// Fired after a hit was queued, so the list can refresh.
  added: [name: string];
}>();

const query = ref("");
const hits = ref<SearchHit[]>([]);
const providerErrors = ref<string[]>([]);
const searched = ref(false);
const busy = ref(false);
const error = ref("");
const added = ref<Set<string>>(new Set());

const dialogEl = ref<HTMLElement | null>(null);
let releaseFocus: (() => void) | null = null;

onMounted(() => {
  if (dialogEl.value) releaseFocus = trapFocus(dialogEl.value);
});
onBeforeUnmount(() => releaseFocus?.());

function key(hit: SearchHit, index: number): string {
  return `${hit.provider}:${hit.title}:${index}`;
}

async function run(): Promise<void> {
  const text = query.value.trim();
  if (!text) {
    error.value = t("search.needQuery");
    return;
  }
  busy.value = true;
  error.value = "";
  providerErrors.value = [];
  added.value = new Set();
  try {
    const result = await api.searchIndexers(text);
    hits.value = result.hits;
    providerErrors.value = result.errors;
    searched.value = true;
  } catch (failure) {
    error.value = failure instanceof Error ? failure.message : String(failure);
  } finally {
    busy.value = false;
  }
}

async function add(hit: SearchHit, index: number): Promise<void> {
  busy.value = true;
  error.value = "";
  try {
    await api.addSearchHit(hit);
    added.value = new Set(added.value).add(key(hit, index));
    emit("added", hit.title);
  } catch (failure) {
    // A duplicate is not an error: the torrent is already in the list.
    const message = failure instanceof Error ? failure.message : String(failure);
    if (/already|409/i.test(message)) {
      added.value = new Set(added.value).add(key(hit, index));
      emit("added", hit.title);
    } else {
      error.value = message;
    }
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <Teleport to="body">
    <div
      class="sheet-backdrop"
      tabindex="-1"
      @click.self="emit('close')"
      @keydown.esc="emit('close')"
    >
      <dialog
        ref="dialogEl"
        open
        class="sheet"
        aria-modal="true"
        :aria-label="t('search.title')"
        @keydown.esc="emit('close')"
      >
        <div class="sheet-handle" aria-hidden="true" />
        <header class="sheet-head">
          <div>
            <h2>{{ t("search.title") }}</h2>
            <p>{{ t("search.subtitle") }}</p>
          </div>
          <button
            class="icon-button"
            :aria-label="t('sheet.close')"
            @click="emit('close')"
          >
            ✕
          </button>
        </header>

        <div class="search-bar">
          <input
            v-model="query"
            type="search"
            :placeholder="t('search.placeholder')"
            :aria-label="t('search.placeholder')"
            autocapitalize="off"
            spellcheck="false"
            @keydown.enter.prevent="run"
          />
          <button class="action primary" :disabled="busy" @click="run">
            {{ t("search.run") }}
          </button>
        </div>

        <p v-if="error" class="form-error">{{ error }}</p>
        <p v-for="note in providerErrors" :key="note" class="search-note">
          {{ t("search.providerError", { provider: note }) }}
        </p>
        <p v-if="busy" class="search-note">{{ t("search.waiting") }}</p>

        <ul v-if="hits.length" class="search-list">
          <li v-for="(hit, index) in hits" :key="key(hit, index)">
            <div class="search-main">
              <span class="search-title">{{ hit.title }}</span>
              <span class="search-meta">
                {{ hit.provider }} · {{ formatBytes(hit.size_bytes) }} ·
                {{ t("search.seeds", { seeds: hit.seeds, peers: hit.peers }) }}
              </span>
            </div>
            <div class="search-actions">
              <a
                v-if="hit.details_url"
                class="action compact"
                :href="hit.details_url"
                target="_blank"
                rel="noopener noreferrer"
              >
                {{ t("search.open") }}
              </a>
              <button
                class="action primary compact"
                :disabled="!canWrite || busy || added.has(key(hit, index))"
                @click="add(hit, index)"
              >
                {{
                  added.has(key(hit, index))
                    ? t("search.added")
                    : t("search.add")
                }}
              </button>
            </div>
          </li>
        </ul>
        <p v-else-if="searched && !busy" class="files-empty">
          {{ t("search.empty") }}
        </p>
        <p v-if="!canWrite" class="readonly-note">{{ t("auth.readonly") }}</p>
      </dialog>
    </div>
  </Teleport>
</template>
