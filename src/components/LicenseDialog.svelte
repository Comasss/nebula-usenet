<!-- SPDX-License-Identifier: AGPL-3.0-only
     Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE. -->
<script>
  // La licencia y los avisos van dentro de la app: así, quien reparte una copia los reparte con ella.
  import { t } from '../lib/i18n.svelte.js';
  import Modal from './Modal.svelte';

  let { onclose } = $props();

  // En los archivos las líneas se cortan a unas 80 columnas. Se juntan las de un mismo párrafo (las
  // largas) para que se lean bien a cualquier ancho; las cortas son títulos y se quedan en su línea.
  const paragraphs = (text) =>
    text.trim().split(/\n\s*\n/).map((p) => p.trim().replace(/([^\n]{45,})\n\s*/g, '$1 ').replace(/\n\s+/g, '\n'));
  const texts = Promise.all([import('../../NOTICE?raw'), import('../../LICENSE?raw')]).then((files) => files.map((f) => paragraphs(f.default)));
</script>

<Modal title={t('settings.license.view')} subtitle="GNU Affero General Public License v3" icon="book" width={680} {onclose}>
  <!-- El texto legal está en inglés en todos los idiomas. -->
  <div class="selectable" lang="en" dir="ltr">
    {#await texts then parts}
      {#each parts as part}
        <section>
          {#each part as p}<p>{p}</p>{/each}
        </section>
      {/each}
    {:catch}
      <p>https://www.gnu.org/licenses/agpl-3.0.html</p>
    {/await}
  </div>
</Modal>

<style>
  p { margin: 0 0 12px; font-size: 12.5px; line-height: 1.6; color: var(--text-2); white-space: pre-line; overflow-wrap: anywhere; }
  section + section { margin-top: 20px; padding-top: 20px; border-top: 1px solid var(--border); }
</style>
