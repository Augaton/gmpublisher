<script>
	import { taskHeight, tasksMax, tasks } from '../transactions.js';
	import Task from './Task.svelte';

	$: visible = $tasks.filter(task => !task.expired);
	// Tasks stack up from the bottom
	$: offset = Math.max($tasksMax - visible.length, 0);
	$: height = (taskHeight * $tasksMax) + ((taskHeight / 2) * Math.max($tasksMax - 1, 0));
</script>

<div id="tasks" style="height: {height}px">
	{#each $tasks as task (task)}
		<Task {task} pos={visible.indexOf(task) + offset}/>
	{/each}
</div>

<style>
	#tasks {
		position: absolute;
		line-height: 0;
		width: 100%;
		bottom: 0;
		left: 0;
		pointer-events: none;
		-webkit-pointer-events: none;
		z-index: 9999;
		text-align: center;
		display: inline-grid;
		justify-content: center;
		grid-template-columns: 45vw;
		overflow-y: hidden;
		padding-top: 24.5px;
		padding-bottom: 24.5px;
		box-sizing: content-box;
	}
</style>
