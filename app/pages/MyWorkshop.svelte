<script>
	import { Steam } from '../steam';
	import AddonScroller from '../components/AddonScroller.svelte';
	import { _ } from 'svelte-i18n';
	import { writable } from 'svelte/store';
	import PreparePublish, { newAddonRequested, remountAddonScroller } from '../components/PreparePublish.svelte';
	import { afterUpdate } from 'svelte';
	import { invoke } from '@tauri-apps/api/core';

	let unpublished = [];
	function getPage(page) {
		const addons = Steam.getMyWorkshop(page);
		addons.then(async ([_, addons]) => {
			const ids = addons.map(addon => addon.workshop.id);
			// This can take a while, as it reads the files that seem to have changed
			const changed = await invoke('unpublished_changes', { ids });
			unpublished = unpublished.filter(id => !ids.includes(id)).concat(changed);
		}).catch(() => {}); // the scroller shows why the page can't be loaded
		return addons;
	}

	let updatingAddon = writable(null);
	let preparePublish = writable(false);

	function togglePreparePublish() {
		$updatingAddon = null;
		$preparePublish = !$preparePublish;
	}

	$: if ($newAddonRequested) {
		$newAddonRequested = false;
		$updatingAddon = null;
		$preparePublish = true;
	}

	async function editPublishedAddon(_, addon) {
		const addonAwaited = await addon;
		if (addonAwaited != $updatingAddon) {
			$updatingAddon = addonAwaited;
		}
		$preparePublish = !$preparePublish;
	}

	afterUpdate(() => {
		if ($remountAddonScroller) {
			$remountAddonScroller = false;
		}
	});
</script>

{#if !$remountAddonScroller}
	<AddonScroller {getPage} {unpublished} onClick={editPublishedAddon} onNewAddonClick={togglePreparePublish}/>
{/if}

<PreparePublish {preparePublish} {updatingAddon}/>
