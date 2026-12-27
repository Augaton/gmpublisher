<script>
	import { _ } from 'svelte-i18n';
	import { tick } from 'svelte';
	import { invoke } from '@tauri-apps/api/core';
	import { getCurrentWebview } from '@tauri-apps/api/webview';
	import Icon from './Icon.svelte';
	import { activeItem } from './NavSidebar.svelte';
	import { newAddonRequested, openForm } from './PreparePublish.svelte';
	import { playSound } from '../sounds';
	import { taskMessage } from '../transactions';

	let dragging = false;

	getCurrentWebview().onDragDropEvent(({ payload }) => {
		dragging = payload.type === 'enter' || payload.type === 'over';
		if (payload.type === 'drop') dropped(payload.paths);
	});

	async function dropped(paths) {
		const gmas = paths.filter(path => /\.gma$/i.test(path));
		if (gmas.length > 0) {
			invoke('downloader_extract_gmas', { paths: gmas });
			playSound('success');
			taskMessage($_('sent_to_downloader'));
			return;
		}

		const path = paths[0];
		if (!path) return; // something else than a file
		const isDirectory = await invoke('check_dir', { path });

		if (isDirectory && !$openForm && !document.querySelector('modal.active')) {
			$activeItem = 0; // My Workshop, which has the form for a new addon
			await tick();
			$newAddonRequested = true;
			await tick();
			$newAddonRequested = false;
		}

		if ($openForm && (isDirectory || /\.(jpe?g|png|gif)$/i.test(path))) {
			$openForm(path, isDirectory);
		} else {
			playSound('error');
		}
	}
</script>

<div id="file-drop" class:dragging>
	<Icon name="FolderAdd" size="6rem" stroke-width="1"/>
	<div>{$_('drop_files')}</div>
</div>

<style>
	#file-drop {
		position: fixed;
		inset: 0;
		z-index: 9999;
		display: flex;
		flex-direction: column;
		justify-content: center;
		align-items: center;
		gap: 1rem;
		padding: 2rem;
		text-align: center;
		font-size: 1.3em;
		background-color: rgba(0, 0, 0, .7);
		opacity: 0;
		visibility: hidden;
		pointer-events: none;
		-webkit-pointer-events: none;
		transition: opacity .25s, visibility .25s;
	}
	#file-drop.dragging {
		opacity: 1;
		visibility: visible;
	}
</style>
