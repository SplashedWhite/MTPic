<script lang="ts">
  export let name:
    | "phone"
    | "cable"
    | "folder"
    | "drive"
    | "check"
    | "chevron-right"
    | "chevron-down";
  export let size = 24;
  export let strokeWidth = 1.7;
</script>

<svg
  aria-hidden="true"
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width={strokeWidth}
  stroke-linecap="round"
  stroke-linejoin="round"
>
  {#if name === "phone"}
    <rect x="6.5" y="2.5" width="11" height="19" rx="2.5" />
    <path d="M10 18.5h4" />
  {:else if name === "cable"}
    <path d="M9 3v5m6-5v5M7 8h10v2a5 5 0 0 1-5 5v0a5 5 0 0 0-5 5v1" />
  {:else if name === "folder"}
    <path d="M3.5 6.5h6l2 2h9v9.5a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z" />
  {:else if name === "drive"}
    <rect x="3" y="5" width="18" height="14" rx="3" />
    <path d="M3 14h18m-4 2.5h.01" />
  {:else if name === "check"}
    <path d="m5 12.5 4.2 4.2L19 7" />
  {:else if name === "chevron-down"}
    <path d="m7 9.5 5 5 5-5" />
  {:else}
    <path d="m9.5 7 5 5-5 5" />
  {/if}
</svg>
