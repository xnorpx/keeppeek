<script lang="ts">
	type Props = {
		class?: string;
	};

	let { class: className = 'size-[30px]' }: Props = $props();
</script>

<svg
	viewBox="0 0 64 64"
	class="block shrink-0 rounded-[7px] border border-hairline-strong bg-[#060709] {className}"
	aria-hidden="true"
>
	<rect width="64" height="64" rx="14" fill="#060709" />
	<path d="M7 32C14 20 23 15 32 15s18 5 25 17c-7 12-16 17-25 17S14 44 7 32Z" fill="#3C424E" />
	<path d="M11 32c6-9 13-13 21-13s15 4 21 13c-6 9-13 13-21 13S17 41 11 32Z" fill="#090B0E" />
	<circle cx="32" cy="32" r="12.5" fill="#5A6270" stroke="#BE4B12" stroke-width="1.2" />
	<circle cx="32" cy="23.5" r="2.1" fill="#090B0E" />
	<circle cx="39.4" cy="27.8" r="2.1" fill="#090B0E" />
	<circle cx="39.4" cy="36.2" r="2.1" fill="#090B0E" />
	<circle cx="32" cy="40.5" r="2.1" fill="#090B0E" />
	<circle cx="24.6" cy="36.2" r="2.1" fill="#090B0E" />
	<circle cx="24.6" cy="27.8" r="2.1" fill="#090B0E" />
	<circle cx="32" cy="32" r="6.5" fill="#BE4B12" />
	<circle cx="32" cy="32" r="4.6" fill="#060910" />
	<circle cx="30.4" cy="30.4" r="1.3" fill="#ECEEF2" />
	<path
		d="M14 46q18 11 36 0"
		fill="none"
		stroke="#E37C47"
		stroke-width="2.2"
		stroke-linecap="round"
	/>
</svg>
