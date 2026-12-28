<script context="module">
	// What is being published or waiting in the queue: the ids of the addons, or the paths of the new ones
	export const publishing = writable([]);
	export const remountAddonScroller = writable(false);
	export const newAddonRequested = writable(false);
	// What to do with a file or a folder dropped on the form, if it is open
	export const openForm = writable(null);
</script>

<script>
	import { clickable } from '../clickable';
	import { _ } from 'svelte-i18n';
	import Modal from '../components/Modal.svelte';
	import Icon from './Icon.svelte';
	import { tippyFollow, tippy } from '../tippy';
	import * as dialog from '@tauri-apps/plugin-dialog';
	import { invoke } from '@tauri-apps/api/core';
	import { playSound } from '../sounds';
	import FileBrowser from './FileBrowser.svelte';
	import { writable } from 'svelte/store';
	import { taskError, Transaction } from '../transactions';
	import filesize from 'filesize';
	import Loading from './Loading.svelte';
	import { translateError } from '../i18n';
	import { Steam } from '../steam';
	import { onDestroy, onMount } from 'svelte';

	export let updatingAddon = null;
	export let preparePublish;

	function togglePreparePublish() {
		$preparePublish = !$preparePublish;
	}

	let gmaIcon;
	let gmaIconPath = null;
	let gmaIconBase64;
	let gmaEntries = writable([]);
	let gmaSize;
	let uncompressedTextures = [];
	let readyForPublish = false;
	let ignoreGlobs = AppSettings.ignore_globs;
	let addonIgnoreGlobs = [];
	let thisAddonOnly = false;

	let titleInput;
	let addonTypeInput;
	let notes = ''; // the changelog of an update, or the description of a new addon

	$: publishingKey = $updatingAddon ? $updatingAddon.id : pathValue;
	$: isPublishing = $publishing.includes(publishingKey);

	let upscale;
	let canUpscale = false;

	let pathInput;
	let pathInputContainer;
	let pathValue = '';
	let pathFailMessage = null;
	function browseAddon() {
		dialog.open({ directory: true }).then(path => {
			if (path && path.length > 0) {
				checkPath(path);
			}
		});
	}

	function browseIcon() {
		dialog.open({

			filters: [{
				extensions: ['jpg', 'jpeg', 'png', 'gif'],
				name: $_('icon_file_pick')
			}]

		}).then(path => {
			if (path) {
				chooseIcon(path);
			}
		});
	}
	function chooseIcon(path) {
		invoke('verify_icon', { path }).then(([base64, can_upscale]) => {
			canUpscale = can_upscale;
			gmaIconPath = path;
			gmaIconBase64 = base64;
		}, taskError);
	}
	function removeIcon() {
		gmaIconPath = null;
		gmaIconBase64 = null;
		canUpscale = false;
	}

	let lastCheck = 0;
	function checkPath(path, successSound) {
		// The form may have moved on to another folder or addon by the time this one is checked
		const check = ++lastCheck;
		return invoke('verify_whitelist', { path, addonIgnore: addonIgnoreGlobs }).then(([entries, size, uncompressed]) => {
			if (check !== lastCheck) return;

			$gmaEntries = entries;
			gmaSize = size;
			uncompressedTextures = uncompressed;

			pathFailMessage = null;
			tippyFollow(pathInputContainer, pathFailMessage);

			pathValue = path;

			if (successSound) playSound('success');

			checkForm();

		}, (err) => {
			if (check !== lastCheck) return;

			$gmaEntries = [];
			uncompressedTextures = [];
			pathValue = pathInput.value;
			pathFailMessage = translateError(err);

			tippyFollow(pathInputContainer, pathFailMessage);
			playSound('error');

			pathValue = path;

			checkForm();

		});
	}

	async function onPathChanged(path, playSound) {
		if (path.length > 0) {
			await checkPath(path, playSound);
		} else {
			pathFailMessage = null;
			tippyFollow(pathInputContainer, pathFailMessage);
			pathValue = '';
			uncompressedTextures = [];
			checkForm(false);
		}
	}

	function dropped(path, isDirectory) {
		if (isDirectory) {
			onPathChanged(path, true);
		} else {
			chooseIcon(path);
		}
	}
	let wasOpen = false;
	$: if ($preparePublish !== wasOpen) {
		wasOpen = $preparePublish;
		$openForm = wasOpen ? dropped : null;
	}
	onDestroy(() => {
		if (wasOpen) $openForm = null;
	});

	let tagChoiceContainer;
	let chosenAddonTags = [null, null, null];
	const addonTags = ['fun', 'roleplay', 'scenic', 'movie', 'realism', 'cartoon', 'water', 'comic', 'build'];
	const addonTypes = ['ServerContent', 'gamemode', 'map', 'weapon', 'vehicle', 'npc', 'tool', 'effects', 'model', 'entity'];
	function tagChosen() {
		const chosen = [];
		tagChoiceContainer.querySelectorAll(':scope > .tag-choice').forEach((choice, i) => {
			if (choice.value !== 'default') {
				if (chosen.findIndex(choice => choice === choice.value) !== -1) {
					choice.value = 'default';
					chosen[i] = null;
				} else {
					chosen[i] = choice.value;
				}
			}
		});
		chosenAddonTags = chosen;
	}

	function openEntry(path) {
		invoke('open', { path: pathValue + PATH_SEPARATOR + path });
	}

	function openAddon() {
		invoke('open', { path: pathValue });
	}

	async function updateIgnoreGlobs(globs, addonOnly) {
		if (addonOnly) {
			addonIgnoreGlobs = globs;
			// A new addon has no id yet, its patterns are saved once it is published
			if ($updatingAddon) AppSettings.addon_ignore_globs[$updatingAddon.id] = globs;
		} else {
			AppSettings.ignore_globs = ignoreGlobs = globs;
		}
		await invoke('update_settings', { settings: AppSettings });
		if (pathValue.length > 0) checkPath(pathValue);
	}
	function ignoreKeyPress(e) {
		if (e.which === 13 || e.keyCode === 13 || e.key === 'Enter') {
			e.preventDefault();
			const ignore = this.value.trim();
			const globs = thisAddonOnly ? addonIgnoreGlobs : AppSettings.ignore_globs;
			if (ignore.length > 0 && !globs.includes(ignore)) {
				updateIgnoreGlobs([...globs, ignore], thisAddonOnly);
			}
			this.value = '';
		}
	}
	function removeIgnore(ignore, addonOnly) {
		const globs = addonOnly ? addonIgnoreGlobs : AppSettings.ignore_globs;
		updateIgnoreGlobs(globs.filter(glob => glob !== ignore), addonOnly);
	}

	function startPublishing(command, args, defaultStatus) {
		const key = publishingKey;
		const stopPublishing = () => $publishing = $publishing.filter(other => other !== key);
		$publishing = [...$publishing, key];
		playSound('success');

		// The form may show another addon by the time this one leaves the queue
		const size = gmaSize ?? 0;

		// The current step of the upload, and its size once Steam knows it
		let step;
		let stepSize = 0;

		invoke(command, args).then(transactionId => {
			const transaction = new Transaction(transactionId, transaction => {
				const pct = transaction.progress;
				const text = $_(transaction.status ?? defaultStatus, { values: {
					pct,
					data: filesize((pct / 100) * size),
					dataTotal: filesize(size)
				}});
				if (stepSize === 0) return text;
				return `${text} ${pct}% (${filesize((pct / 100) * stepSize, { round: 0 })} / ${filesize(stepSize, { round: 0 })})`;
			}, titleInput.value.trim());

			transaction.listen(event => {
				if (event.msg && event.msg !== step) {
					step = event.msg;
					stepSize = 0;
				} else if (event.stream && typeof event.data === 'number') {
					stepSize = event.data;
				}

				if (event.finished) {
					$remountAddonScroller = true;
					Steam.MyWorkshop = [];
				}

				if (event.finished || event.error || event.cancelled) {
					stopPublishing();
				}
			});
		}, stopPublishing);
	}

	function publish() {
		if (!readyForPublish || isPublishing) return;

		startPublishing('publish', {

			contentPathSrc: pathValue,

			title: titleInput.value.trim(),
			tags: chosenAddonTags.filter(tag => !!tag),
			addonType: addonTypeInput.value,

			iconPath: gmaIconPath,
			upscale: canUpscale && upscale.checked,

			updateId: $updatingAddon?.id,
			changes: $updatingAddon ? notes : null,
			description: $updatingAddon ? null : notes,

			addonIgnore: addonIgnoreGlobs,

		}, 'PUBLISH_PACKING');
	}

	function isFormValid() {
		if (pathValue.length === 0 || pathFailMessage !== null) return false;

		if (titleInput.value.trim().length === 0) return false;

		if (addonTypeInput.value === 'default') return false;

		return true;
	}

	function checkForm(sound) {
		const isValid = isFormValid();
		if (isValid !== readyForPublish) {
			readyForPublish = isValid;
			if (sound !== false) {
				if (readyForPublish) {
					playSound('btn-on');
				} else {
					playSound('btn-off');
				}
			}
		}
	}

	const tagSearchMax = Math.max(addonTypes.length, addonTags.length);
	onMount(() => updatingAddon.subscribe(async updatingAddon => {
		lastCheck++;
		notes = '';
		$gmaEntries = [];
		gmaSize = null;
		uncompressedTextures = [];
		ignoreGlobs = AppSettings.ignore_globs;
		addonIgnoreGlobs = AppSettings.addon_ignore_globs[updatingAddon?.id] ?? [];

		if (!updatingAddon) {
			gmaIconPath = null;
			gmaIconBase64 = null;
			readyForPublish = false;
			titleInput.value = '';
			addonTypeInput.value = 'default';
			upscale.checked = AppSettings.upscale_addon_icon;
			upscale = upscale;
			canUpscale = false;
			pathInput.value = '';
			pathValue = '';
			pathFailMessage = null;
			chosenAddonTags = [null, null, null];
			return;
		}

		canUpscale = false;

		gmaIconPath = null;
		gmaIconBase64 = updatingAddon.previewUrl;

		if (updatingAddon.id in AppSettings.my_workshop_local_paths) {
			await onPathChanged(AppSettings.my_workshop_local_paths[updatingAddon.id]);
		} else {
			pathValue = '';
			pathFailMessage = null;
		}

		addonTypeInput.value = 'default';
		addonTypeInput = addonTypeInput;

		chosenAddonTags = [null, null, null];
		let chosen = 0;
		for (let i = 0; i < updatingAddon.tags.length; i++) {
			if (updatingAddon.tags[i] === 'ServerContent') {
				addonTypeInput.value = 'ServerContent';
				addonTypeInput = addonTypeInput;
				continue;
			}
			if (updatingAddon.tags[i] === 'Addon') continue;

			const tag = updatingAddon.tags[i].toLowerCase();
			let search = -1;
			while (++search < tagSearchMax) {
				if (addonTags[search] === tag) {
					chosenAddonTags[chosen++] = tag;
				} else if (addonTypes[search] === tag) {
					addonTypeInput.value = tag;
					addonTypeInput = addonTypeInput;
				}
			}
		}
		chosenAddonTags = chosenAddonTags;

		titleInput.value = updatingAddon.title;
		titleInput = titleInput;

		checkForm(false);
	}));

	function publishIcon() {
		if (isPublishing || !gmaIconPath || !$updatingAddon) return;

		startPublishing('publish_icon', {

			iconPath: gmaIconPath,
			upscale: canUpscale && upscale.checked,
			addonId: $updatingAddon.id,

		}, 'PUBLISH_PROCESSING_ICON');
	}
</script>

<Modal id="prepare-publish" active={$preparePublish} cancel={togglePreparePublish}>
	<div id="details-container" class="hide-scroll">
		{#if $updatingAddon}
			<div id="ws-link"><a class="color" href="https://steamcommunity.com/sharedfiles/filedetails/?id={$updatingAddon.id}" target="_blank">{$_('workshop_page')}<Icon name="LinkOut" size=".8rem"/></a></div>
		{/if}

		{#if gmaIconBase64}
			<div id="icon-container" on:click={browseIcon}>
				<div id="addon-icon-background" style="background-image: url('{gmaIconBase64}')"></div>
				{#if canUpscale && upscale.checked}
					<div id="addon-icon" class="upscale">
						<img src={gmaIconBase64} bind:this={gmaIcon}/>
						<img src="/img/gmpublisher_default_icon.png"/>
					</div>
				{:else}
					<div id="addon-icon">
						<img src={gmaIconBase64} bind:this={gmaIcon}/>
					</div>
				{/if}
			</div>
		{:else}
			<div id="icon-container" on:click={browseIcon}>
				<div id="addon-icon-background" style="background-image: url('/img/gmpublisher_default_icon.png')"></div>
				<div id="addon-icon"><img src="/img/gmpublisher_default_icon.png" bind:this={gmaIcon}/></div>
			</div>
		{/if}
		<div id="icon-browse-container">
			{#if gmaIconBase64 && !$updatingAddon}
				<div id="icon-browse" use:clickable on:click={removeIcon}><Icon name="Cross" size="1rem"/>{$_('remove_icon')}</div>
			{:else}
				<div id="icon-browse" use:clickable on:click={browseIcon}><Icon name="Folder" size="1rem"/>{$_('browse')}</div>
			{/if}
			{#if $updatingAddon && !isPublishing}
				<div id="icon-publish" use:clickable={$_('publish_icon')} on:click={publishIcon} use:tippy={$_('publish_icon')} class:disabled={gmaIconPath == null}><Icon name="CloudUpload" size="1rem"/></div>
			{/if}
		</div>
		<p>{$_('icon_instructions')}</p>
		<div id="upscale-container">
			<label class:disabled={!canUpscale}>
				<input type="checkbox" id="upscale" bind:this={upscale} checked={AppSettings.upscale_addon_icon} disabled={!canUpscale} on:change={() => upscale = upscale}/>
				{$_('upscale_addon_icon')}
			</label>
		</div>

		<div class="path-container" bind:this={pathInputContainer}>
			<input type="text" class:error={pathFailMessage?.length > 0} bind:this={pathInput} id="path" placeholder={$_('addon_path')} required on:change={() => onPathChanged(pathInput.value, true)} value={pathValue}/>
			<div class="browse icon-button" use:clickable={$_('browse')} on:click={browseAddon}><Icon name="Folder" size="1rem"/></div>
		</div>

		<span use:tippy={$updatingAddon ? $_('update_addon_title_via_steam') : null}>
			<input type="text" id="title" placeholder={$_('addon_title')} disabled={$updatingAddon} maxlength="128" bind:this={titleInput} on:input={checkForm} on:change={checkForm}/>
		</span>

		<select id="addon-type" bind:this={addonTypeInput} on:blur={checkForm} on:change={checkForm}>
			<option value="default" selected hidden disabled>{$_('addon_type')}</option>
			{#each addonTypes as addonType}
				<option value={addonType}>{$_('addon_types.' + addonType)}</option>
			{/each}
		</select>

		<div id="addon-tags" on:blur={checkForm} on:change={checkForm} bind:this={tagChoiceContainer}>
			<select on:change={tagChosen} class="tag-choice" value={chosenAddonTags[0] ?? 'default'}>
				<option value="default">{$_('tag_1')}</option>
				{#each addonTags as tag}
					{#if chosenAddonTags.findIndex(choice => choice === tag) === -1}
						<option value={tag}>{$_('addon_tags.' + tag)}</option>
					{:else}
						<option value={tag} disabled>{$_('addon_tags.' + tag)}</option>
					{/if}
				{/each}
			</select>
			<select on:change={tagChosen} class="tag-choice" value={chosenAddonTags[1] ?? 'default'}>
				<option value="default">{$_('tag_2')}</option>
				{#each addonTags as tag}
					{#if chosenAddonTags.findIndex(choice => choice === tag) === -1}
						<option value={tag}>{$_('addon_tags.' + tag)}</option>
					{:else}
						<option value={tag} disabled>{$_('addon_tags.' + tag)}</option>
					{/if}
				{/each}
			</select>
			<select on:change={tagChosen} class="tag-choice" value={chosenAddonTags[2] ?? 'default'}>
				<option value="default">{$_('tag_3')}</option>
				{#each addonTags as tag}
					{#if chosenAddonTags.findIndex(choice => choice === tag) === -1}
						<option value={tag}>{$_('addon_tags.' + tag)}</option>
					{:else}
						<option value={tag} disabled>{$_('addon_tags.' + tag)}</option>
					{/if}
				{/each}
			</select>
		</div>

		{#if $updatingAddon}
			<div id="publish-btn" use:clickable on:click={publish} class:disabled={!readyForPublish || isPublishing} use:tippyFollow={$_('update_warning', { values: { title: $updatingAddon.title, id: $updatingAddon.id } })}>
				{#if isPublishing}
					<Loading size="1.1rem"/>
				{:else}
					<Icon name="CloudUpload" size="1.1rem"/>{$_('update_exclamation')}
				{/if}
			</div>
		{:else}
			<div id="publish-btn" use:clickable on:click={publish} class:disabled={!readyForPublish || isPublishing}>
				{#if isPublishing}
					<Loading size="1.1rem"/>
				{:else}
					<Icon name="CloudUpload" size="1.1rem"/>{$_('publish_exclamation')}
				{/if}
			</div>
		{/if}
	</div>

	<div id="middle-column">
		<FileBrowser fileSelect={path => onPathChanged(path)} background={true} browsePath={pathValue.length > 0 ? pathValue : null} entriesList={gmaEntries} {openEntry} open={openAddon} size={gmaSize}/>

		{#if uncompressedTextures.length > 0}
			<details id="uncompressed">
				<summary><Icon name="TriangleAlert" size="1rem"/>{$_('uncompressed_textures', { values: {
					n: uncompressedTextures.length,
					size: filesize(uncompressedTextures.reduce((total, { saved }) => total + saved, 0)),
				}})}</summary>
				<div>{$_('uncompressed_textures_hint')}</div>
				<ul class="hide-scroll">
					{#each uncompressedTextures as { path, saved }}
						<li><span class="select">{path}</span><span>-{filesize(saved)}</span></li>
					{/each}
				</ul>
			</details>
		{/if}

		<div id="changes-container">
			<textarea id="changes" bind:value={notes} aria-label={$_($updatingAddon ? 'changelog' : 'description')} maxlength="7999"></textarea>
			<div class:hidden={notes.length > 0}>{$_($updatingAddon ? 'changelog' : 'description')}</div>
		</div>
	</div>

	<div id="ignore">
		<div class="title">{$_('ignored_file_patterns')}</div>
		<input type="text" placeholder={$_('add_ellipsis')} on:keypress={ignoreKeyPress}/>
		<label>
			<input type="checkbox" bind:checked={thisAddonOnly}/>
			{$_('this_addon_only')}
		</label>
		<div class="hide-scroll">
			{#each addonIgnoreGlobs as ignore}
				<div class="addon" use:clickable use:tippyFollow={$_('ignored_for_this_addon')} on:click={() => removeIgnore(ignore, true)}>{ignore}</div>
			{/each}
			{#each ignoreGlobs as ignore}
				<div use:clickable on:click={() => removeIgnore(ignore, false)}>{ignore}</div>
			{/each}
			{#each window.DEFAULT_IGNORE_GLOBS as ignore}
				<div class="default" use:tippyFollow={$_('ignored_for_convenience')}>{ignore}</div>
			{/each}
		</div>
	</div>
</Modal>

<style>
	:global(#prepare-publish > div) {
		display: flex;
		width: 70rem;
		min-height: 0;
		height: min-content;
		padding: 1.5rem;
	}
	@media (max-width: 70rem), (max-height: 44rem) {
		:global(#prepare-publish > .hide-scroll) {
			width: 100%;
			height: 100%;
			margin: 0;
			max-width: 100%;
			max-height: 100%;
		}
	}
	#details-container {
		width: 18rem;
		display: flex;
		flex-direction: column;
	}
	#middle-column {
		flex: 1;
		margin-left: 1.5rem;
		margin-right: 1.5rem;
		display: flex;
		flex-direction: column;
		min-width: 13rem;
	}

	#middle-column > :global(#file-browser) {
		border-radius: .4rem;
		overflow: hidden;
		flex: 1;
		flex-basis: 0;
	}

	input[type='text'] {
		appearance: none;
		font: inherit;
		border-radius: 4px;
		border: none;
		background: rgba(255,255,255,.1);
		box-shadow: 0px 0px 2px 0px rgba(0, 0, 0, .4);
		padding: .7rem;
		color: #fff;
		font-size: .85em;
		width: 100%;
	}
	input[type='text'][disabled] {
		opacity: 0.5;
	}
	input[type='text']:focus {
		box-shadow: inset 0 0 0px 1.5px #127cff;
		outline: none;
	}
	input[type='text'].error {
		outline: none !important;
		box-shadow: inset 0 0 0px 1.5px var(--error) !important;
	}
	.path-container {
		display: flex;
	}
	.path-container > input {
		flex: 1;
	}
	.browse {
		margin-left: .75rem;
		padding: .7rem;
		width: 2.4rem;
		height: 2.4rem;
		display: flex;
	}
	#icon-container {
		position: relative;
		overflow: hidden;
		cursor: pointer;
		background-color: #101010;
		box-shadow: inset 0 0 6px 2px rgb(0 0 0 / 20%);
		border: 1px solid #101010;
		border-radius: .4rem;
	}
	#icon-browse-container {
		display: flex;
	}
	#icon-browse {
		flex: 1;
	}
	#icon-browse, #icon-publish {
		cursor: pointer;
		background: #313131;
		box-shadow: 0px 0px 2px 0px rgb(0 0 0 / 40%);
		border-radius: 4px;
		padding: .7rem;
		display: flex;
		align-items: center;
		justify-content: center;
	}
	#icon-publish {
		margin-left: .5rem;
		background-color: var(--neutral);
		transition: background-color .5s;
	}
	#icon-publish.disabled {
		cursor: default;
		background-color: #313131;
	}
	#icon-browse:active, #icon-publish:active {
		background: #252525;
	}
	#icon-browse > :global(.icon) {
		margin-right: .5rem;
	}
	#addon-icon {
		width: 100%;
		height: 15rem;
		position: relative;
		max-height: 100%;
	}
	#addon-icon img {
		background-image: url('/img/transparency.svg');
		margin: auto;
		top: 0;
		left: 0;
		right: 0;
		bottom: 0;
		max-width: 100%;
		max-height: 100%;
		display: block;
	}
	#addon-icon:not(.upscale) img {
		position: absolute;
	}
	#addon-icon.upscale {
		width: max-content;
		height: 15rem;
		position: relative;
		display: block;
		margin: auto;
	}
	#addon-icon.upscale img {
		height: 100%;
	}
	#addon-icon.upscale > img:first-child {
		position: absolute;
		width: 100%;
	}
	#addon-icon.upscale > img:last-child {
		opacity: 0;
	}
	#addon-icon-background {
		position: absolute;
		width: calc(100% + 10px);
		height: calc(100% + 10px);
		background-size: cover;
		background-position: 50% 50%;
		filter: blur(5px);
		left: -5px;
		top: -5px;
		z-index: 0;
	}

	p {
		white-space: pre-line;
		line-height: 1.6;
		margin-top: 0;
		margin-bottom: 0;
		text-align: center;
	}

	#addon-type {
		display: block;
	}

	#addon-tags {
		display: flex;
	}
	#addon-tags select {
		flex: 1;
		flex-basis: 0;
	}

	#details-container > *:not(:last-child) {
		margin-bottom: 1rem;
	}

	select {
		-webkit-appearance: none;
		-moz-appearance: none;
		appearance: none;
		font: inherit;
		border-radius: 4px;
		border: none;
		background: rgba(255,255,255,.1);
		box-shadow: 0px 0px 2px 0px rgb(0 0 0 / 40%);
		padding: .7rem;
		color: #fff;
		font-size: .85em;
		width: 100%;
		cursor: pointer;
		text-align: center;
		text-align-last: center;
	}
	select:focus {
		box-shadow: inset 0 0 0px 1.5px #127cff;
		outline: none;
	}
	option {
		background: #313131;
		color: #fff;
	}
	option:hover {
		background: #CECECE;
		color: #313131;
	}
	select:nth-child(2) {
		margin-left: 1rem;
		margin-right: 1rem;
	}

	#ignore {
		display: flex;
		flex-direction: column;
		width: 14rem;
	}
	#ignore > .title {
		text-align: center;
		margin-bottom: 1rem;
	}
	#ignore > label {
		display: flex;
		align-items: center;
		cursor: pointer;
		margin-top: .75rem;
		font-size: .9em;
	}
	#ignore > label > input {
		margin-right: .5rem;
	}
	#ignore > .hide-scroll {
		flex: 1;
		flex-basis: 0;
		overflow: auto;
		margin-top: .75rem;
		background-color: #292929;
		box-shadow: inset 0 0 6px 2px rgb(0 0 0 / 20%);
		border: 1px solid #101010;
		border-radius: .4rem;
	}
	#ignore > .hide-scroll > div {
		padding: .6rem;
		font-size: .9em;
		text-align: left;
		transition: background-color .1s;
		word-break: break-all;
	}
	#ignore > .hide-scroll > div:not(.default) {
		cursor: pointer;
	}
	#ignore > .hide-scroll > div.addon {
		box-shadow: inset 3px 0 0 var(--neutral);
	}
	#ignore > .hide-scroll > div.default {
		color: rgba(255,255,255,.5);
	}
	#ignore > .hide-scroll > div:nth-child(2n-1) {
		background-color: rgb(0, 0, 0, .12);
	}

	#publish-btn {
		padding: .7rem;
		text-align: center;
		background-color: var(--neutral);
		z-index: 3;
		box-shadow: 0 0 5px rgba(0, 0, 0, .1);
		cursor: pointer;
		text-shadow: 0px 1px 0px rgba(0, 0, 0, .6);
		line-height: 1;
		border-radius: 4px;
		transition: background-color .5s;
	}
	#publish-btn.disabled {
		background-color: #313131;
	}
	#publish-btn > :global(.icon) {
		margin-right: .25rem;
	}

	#upscale-container > label.disabled {
		opacity: .5;
	}
	#upscale-container > label:not(.disabled) {
		cursor: pointer;
	}
	#upscale-container > label {
		display: flex;
		justify-content: center;
	}
	#upscale-container input {
		margin-right: .5rem;
	}

	#uncompressed {
		margin-top: 1rem;
		font-size: .85em;
		line-height: 1.4;
	}
	#uncompressed > summary {
		cursor: pointer;
	}
	#uncompressed > summary > :global(.icon) {
		margin: 0 .4rem;
		vertical-align: text-bottom;
		color: #ffb300;
	}
	#uncompressed > div {
		margin-top: .5rem;
	}
	#uncompressed > ul {
		list-style: none;
		margin: .5rem 0 0;
		padding: .3rem .6rem;
		max-height: 7rem;
		overflow: auto;
		background-color: #292929;
		border: 1px solid #101010;
		border-radius: .4rem;
	}
	#uncompressed li {
		display: flex;
		justify-content: space-between;
		padding: .2rem 0;
	}
	#uncompressed li > span:first-child {
		word-break: break-all;
	}
	#uncompressed li > span:last-child {
		margin-left: 1rem;
		white-space: nowrap;
	}

	#changes-container {
		position: relative;
	}
	#changes-container > div {
		position: absolute;
		top: 1.5rem;
		left: 0;
		right: 0;
		bottom: 0;
		margin: auto;
		font-size: 1.3em;
		text-shadow: 0px 1px 0px rgb(0 0 0 / 60%);
		opacity: .5;
		pointer-events: none;
		-webkit-pointer-events: none;
		width: min-content;
		height: min-content;
		z-index: 2;
	}
	#changes-container:focus-within > div, #changes-container > div.hidden {
		opacity: 0;
	}
	#changes {
		appearance: none;
		font: inherit;
		border-radius: 4px;
		border: none;
		background: rgba(255,255,255,.1);
		box-shadow: 0px 0px 2px 0px rgb(0 0 0 / 40%);
		padding: .7rem;
		color: #fff;
		font-size: .85em;
		width: 100%;
		min-height: 12.35rem;
		height: 12.35rem;
		max-height: 12.35rem;
		margin-top: 1.5rem;
		resize: none;
		z-index: 1;
		display: block;
	}
	#changes:focus {
		box-shadow: inset 0 0 0px 1.5px #127cff;
		outline: none;
	}

	#ws-link {
		margin-bottom: 1.2rem;
		text-align: center;
	}
	#ws-link :global(.icon) {
		margin-left: .2rem;
	}
</style>
