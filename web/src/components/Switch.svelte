<script lang="ts">
  let { on, disabled = false, label, onchange }: { on: boolean; disabled?: boolean; label: string; onchange: (on: boolean) => void } = $props();
</script>

<button class="switch" class:on role="switch" aria-checked={on} aria-label={label} {disabled}
  onclick={(e) => { e.stopPropagation(); onchange(!on); }}>
  <span class="knob"></span>
</button>

<style>
  .switch { position: relative; width: 46px; height: 26px; padding: 0; border-radius: 999px; background: var(--off); border: none; flex: none; }
  .switch.on { background: var(--on); }
  .knob { position: absolute; top: 3px; left: 3px; width: 20px; height: 20px; border-radius: 50%; background: #fff; transition: transform 0.18s ease; box-shadow: 0 1px 3px rgb(0 0 0 / 0.3); }
  .switch.on .knob { transform: translateX(20px); }
</style>
