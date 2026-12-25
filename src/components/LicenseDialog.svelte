<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // La licencia y los avisos van dentro de la app: así, quien reparte una copia los reparte con ella.
  import { t } from '../lib/i18n.svelte.js';
  import Modal from './Modal.svelte';
  import Icon from './Icon.svelte';

  let { onclose } = $props();

  // En los archivos las líneas se cortan a unas 80 columnas. Se juntan las de un mismo párrafo (las
  // largas) para que se lean bien a cualquier ancho; las cortas son títulos y se quedan en su línea.
  const paragraphs = (file) =>
    file.default.trim().split(/\n\s*\n/).map((p) => p.trim().replace(/([^\n]{45,})\n\s*/g, '$1 ').replace(/\n\s+/g, '\n'));
  const notice = import('../../NOTICE?raw').then(paragraphs);
  // Las demás se cargan al abrirlas. La primera es la de Nebula; las otras, de los componentes que nombra NOTICE.
  const texts = $state([
    { name: 'GNU Affero General Public License v3 (LICENSE)', load: () => import('../../LICENSE?raw'), text: null },
    { name: '7-Zip (7-Zip.txt)', load: () => import('../../licenses/7-Zip.txt?raw'), text: null },
    { name: 'GNU Lesser General Public License v2.1 (LGPL-2.1.txt)', load: () => import('../../licenses/LGPL-2.1.txt?raw'), text: null },
    { name: 'GNU General Public License v2 (GPL-2.0.txt)', load: () => import('../../licenses/GPL-2.0.txt?raw'), text: null },
    { name: 'Apache License 2.0 (Apache-2.0.txt)', load: () => import('../../licenses/Apache-2.0.txt?raw'), text: null },
  ]);
</script>

<Modal title={t('settings.license.view')} subtitle="GNU Affero General Public License v3" icon="book" width={680} {onclose}>
  <!-- El texto legal está en inglés en todos los idiomas. -->
  <div class="selectable" lang="en" dir="ltr">
    {#await notice then parts}
      {#each parts as p}<p>{p}</p>{/each}
    {:catch}
      <p>https://www.gnu.org/licenses/agpl-3.0.html</p>
    {/await}
    {#each texts as x}
      <details ontoggle={(e) => { if (e.currentTarget.open) x.text ??= x.load().then(paragraphs); }}>
        <summary>{x.name} <Icon name="chevron-down" size={16} /></summary>
        {#await x.text then parts}
          {#each parts ?? [] as p}<p>{p}</p>{/each}
        {/await}
      </details>
    {/each}
  </div>
</Modal>

<style>
  p { margin: 0 0 12px; font-size: 12.5px; line-height: 1.6; color: var(--text-2); white-space: pre-line; overflow-wrap: anywhere; }
  details { border-top: 1px solid var(--border); }
  summary { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 12px 2px; font-size: 13px; font-weight: 600; color: var(--text); cursor: pointer; list-style: none; }
  summary::-webkit-details-marker { display: none; }
  summary :global(svg) { flex: none; color: var(--muted); transition: transform 0.15s; }
  details[open] summary :global(svg) { transform: rotate(180deg); }
</style>
