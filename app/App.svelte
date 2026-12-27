<script>
	import { _ } from 'svelte-i18n';
	import TasksOverlay from './components/TasksOverlay.svelte';
	import Navbar from './components/Navbar.svelte';
	import NavSidebar, { pages, activeItem } from './components/NavSidebar.svelte';
	import GitHubStar from './components/GitHubStar.svelte';
	import ContextMenuContainer from './components/ContextMenuContainer.svelte';
	import FileDrop from './components/FileDrop.svelte';
</script>

<main>

	<TasksOverlay/>

	<ContextMenuContainer/>

	<FileDrop/>

	<Navbar/>

	<NavSidebar/>

	<div id="content">
		{#if !$pages[$activeItem].persist && !$pages[$activeItem].background}
			<svelte:component this={$pages[$activeItem].component}/>
		{/if}
		{#each $pages as page, i}
			{#if page.background || (page.persist && page.created)}
				<div class="persist" class:active={$activeItem == i}><svelte:component this={page.component}/></div>
			{/if}
		{/each}
	</div>

	{#if AppData.open_count === 5}
		<GitHubStar/>
	{/if}

</main>

<style>
	main {
		width: 100%;
		height: 100%;
	}

	#content {
		width: 100%;
		height: 100%;
		padding-top: 70px;
		padding-left: min(26.04%, 250px);
	}
	#content .persist {
		height: 100%;
	}
	#content .persist:not(.active) {
		display: none;
	}
</style>
