<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue";

import * as api from "../api";
import { trapFocus } from "../focus";
import { formatBytes } from "../format";
import { t } from "../i18n";
import type { ImportPreview, ImportResult } from "../types";

const emit = defineEmits<{
  close: [];
  /// Fired when a run changed something: torrents added and labels created.
  done: [payload: { added: number; labels: number }];
}>();

const closeButton = ref<HTMLButtonElement | null>(null);
const dialogEl = ref<HTMLElement | null>(null);
let releaseFocus: (() => void) | null = null;

const source = ref("deluge");
// The Debian Deluge layout; the user can point it anywhere on the daemon host.
const stateDir = ref("/var/lib/deluged/config/state");
const configDir = ref("/var/lib/deluged/config");
const preview = ref<ImportPreview | null>(null);
const selected = ref<Set<string>>(new Set());
const result = ref<ImportResult | null>(null);
const busy = ref(false);
const error = ref("");

const allSelected = computed(
  () =>
    !!preview.value &&
    preview.value.torrents.length > 0 &&
    selected.value.size === preview.value.torrents.length,
);

function toggleAll(): void {
  if (!preview.value) return;
  selected.value = allSelected.value
    ? new Set()
    : new Set(preview.value.torrents.map((entry) => entry.info_hash));
}

function toggle(hash: string): void {
  const next = new Set(selected.value);
  if (next.has(hash)) next.delete(hash);
  else next.add(hash);
  selected.value = next;
}

async function loadPreview(): Promise<void> {
  busy.value = true;
  error.value = "";
  result.value = null;
  try {
    preview.value = await api.previewImport({
      source: source.value,
      state_dir: stateDir.value.trim(),
      config_dir: configDir.value.trim(),
    });
    selected.value = new Set(
      preview.value.torrents
        .filter((entry) => !entry.already_present)
        .map((entry) => entry.info_hash),
    );
  } catch (error_) {
    error.value = error_ instanceof Error ? error_.message : t("toast.error");
  } finally {
    busy.value = false;
  }
}

async function run(labelsOnly: boolean): Promise<void> {
  busy.value = true;
  error.value = "";
  try {
    result.value = await api.runImport({
      source: source.value,
      state_dir: stateDir.value.trim(),
      config_dir: configDir.value.trim(),
      info_hashes: labelsOnly ? [] : [...selected.value],
      labels_only: labelsOnly,
    });
    if (result.value.labels_created > 0 || result.value.added > 0) {
      emit("done", {
        added: result.value.added,
        labels: result.value.labels_created,
      });
    }
  } catch (error_) {
    error.value = error_ instanceof Error ? error_.message : t("toast.error");
  } finally {
    busy.value = false;
  }
}

onMounted(() => {
  closeButton.value?.focus();
  if (dialogEl.value) releaseFocus = trapFocus(dialogEl.value);
});
onBeforeUnmount(() => releaseFocus?.());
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
        class="sheet import-sheet"
        aria-modal="true"
        :aria-label="t('import.title')"
        @keydown.esc="emit('close')"
      >
        <div class="sheet-handle" aria-hidden="true" />
        <header class="sheet-head">
          <div>
            <h2>{{ t("import.title") }}</h2>
            <p>{{ t("import.hint") }}</p>
          </div>
          <button
            ref="closeButton"
            class="icon-button"
            :aria-label="t('sheet.close')"
            @click="emit('close')"
          >
            ✕
          </button>
        </header>

        <div class="import-source">
          <label>
            <span>{{ t("import.source") }}</span>
            <select v-model="source">
              <option value="deluge">Deluge</option>
              <option value="utorrent">uTorrent</option>
            </select>
          </label>
          <label>
            <span>{{ t("import.stateDir") }}</span>
            <input v-model="stateDir" type="text" spellcheck="false" />
          </label>
          <label v-if="source === 'deluge'">
            <span>{{ t("import.configDir") }}</span>
            <input v-model="configDir" type="text" spellcheck="false" />
          </label>
        </div>

        <div class="import-actions">
          <button class="action" :disabled="busy" @click="loadPreview">
            {{ t("import.preview") }}
          </button>
          <button class="action" :disabled="busy || selected.size === 0" @click="run(false)">
            {{ t("import.run", { count: selected.size }) }}
          </button>
          <button class="action ghost" :disabled="busy" @click="run(true)">
            {{ t("import.labelsOnly") }}
          </button>
        </div>

        <p v-if="error" class="error-banner">{{ error }}</p>

        <template v-if="preview">
          <div class="import-summary">
            <span>{{ t("import.found", { count: preview.torrents.length }) }}</span>
            <span>{{ t("import.labels", { count: preview.labels.length }) }}</span>
            <span>{{ t("import.present", { count: preview.present }) }}</span>
            <button class="action ghost" @click="toggleAll">
              {{ allSelected ? t("import.none") : t("import.all") }}
            </button>
          </div>

          <ul v-if="preview.warnings.length" class="import-warnings">
            <li v-for="warning in preview.warnings" :key="warning">{{ warning }}</li>
          </ul>

          <ul class="import-list">
            <li v-for="entry in preview.torrents" :key="entry.info_hash">
              <label>
                <input
                  type="checkbox"
                  :checked="selected.has(entry.info_hash)"
                  @change="toggle(entry.info_hash)"
                />
                <span class="name">{{ entry.name }}</span>
                <span class="tag">{{ entry.label || "—" }}</span>
                <span class="size">{{ formatBytes(entry.total_bytes) }}</span>
                <span v-if="entry.already_present" class="present">
                  {{ t("import.has") }}
                </span>
              </label>
            </li>
          </ul>
        </template>

        <div v-if="result" class="import-result">
          <p>
            {{ t("import.result", { added: result.added, skipped: result.skipped, failed: result.failed }) }}
          </p>
          <p v-if="result.labels_created">
            {{ t("import.labelsCreated", { count: result.labels_created }) }}
          </p>
          <ul v-if="result.warnings.length" class="import-warnings">
            <li v-for="warning in result.warnings" :key="warning">{{ warning }}</li>
          </ul>
        </div>
      </dialog>
    </div>
  </Teleport>
</template>
