<script>
	import { writable } from 'svelte/store';
	import { Steam, installedAddonsVersion } from '../steam';
	import AddonScroller from '../components/AddonScroller.svelte';
	import PreviewGMA from '../components/PreviewGMA.svelte';

	let page = 0;
	$: $installedAddonsVersion, page = 0;
	function next() {
		return Steam.getInstalledAddons(++page);
	}

	let previewingGMA = false;
	const promises = writable([new Promise(() => {}), new Promise(() => {})]);
	function onClick(_, workshop, installed) {
		previewingGMA = true;
		$promises = [workshop, installed];
	}
</script>

{#key $installedAddonsVersion}
	<AddonScroller next={next} {onClick}/>
{/key}

<PreviewGMA active={previewingGMA} {promises} cancel={() => previewingGMA = false}/>
