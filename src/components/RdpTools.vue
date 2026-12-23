<script setup lang="ts">
import { RiFolderOpenLine, RiFileCopyLine, RiInformationLine, RiBarChartLine, RiKeyboardLine, RiSettingsLine } from "@remixicon/vue"
import { useI18n } from "vue-i18n"

const { t } = useI18n()
const tools = [
  ["files", RiFolderOpenLine], ["clipboard", RiFileCopyLine], ["hostInfo", RiInformationLine],
  ["display", RiBarChartLine], ["actions", RiKeyboardLine], ["settings", RiSettingsLine],
] as const
defineProps<{ panel: string; disabled: boolean; controller: boolean; actionsEnabled: boolean }>()
const emit = defineEmits<{ select: [name: string]; close: [] }>()
</script>

<template>
  <nav :aria-label="t('rdp.toolbar')" @keydown.esc.prevent.stop="emit('close')">
    <button v-for="[name, icon] in tools" :key="name" type="button"
      :disabled="name === 'actions' ? !actionsEnabled : disabled || (!controller && name !== 'hostInfo' && name !== 'display')"
      :aria-label="t('rdp.' + name)" :title="t('rdp.' + name)" :aria-expanded="panel === name"
      @click="emit('select', name)">
      <component :is="icon" aria-hidden="true" />
    </button>
  </nav>
</template>

<style scoped>
nav { display: flex; flex-direction: column; align-items: center; gap: 4px; height: 100%;
  overflow: hidden auto; scrollbar-width: thin; color: var(--ashell-text-muted); }
nav button { width: 36px; height: 36px; flex: none; display: grid; place-items: center; color: inherit;
  cursor: pointer; border: 0; border-radius: 8px; background: transparent; padding: 0; }
svg { width: 20px; height: 20px; }
button:hover:enabled { background: var(--ashell-hover); color: var(--ashell-text-strong); }
button[aria-expanded=true] { color: var(--ashell-primary); background: color-mix(in srgb, currentColor 14%, transparent); }
button:disabled { opacity: .4; cursor: default; }
button:focus-visible { outline: 2px solid var(--ashell-primary); outline-offset: -2px; }
</style>
