#ifndef LARP_VIEW_HEAP_LAYOUT_INCLUDED
#define LARP_VIEW_HEAP_LAYOUT_INCLUDED

// The build supplies the descriptor count for each installed variant.
// Match descriptor::host::title_end and its reserved single and staged regions.
#ifndef LARP_VIEW_HEAP_SIZE
#define LARP_VIEW_HEAP_SIZE 1000000u
#endif
static const uint NULL_SLOT = LARP_VIEW_HEAP_SIZE - 1u;
static const uint TITLE_LIMIT = NULL_SLOT - 1u - (1u << 17u) - (1u << 18u);
static const uint HEAP_VIEW_SLOT = TITLE_LIMIT + 1u;

// NVIDIA #2811 USER_ZERO immunity for graphics-stage replacement shaders:
// On NVIDIA drivers 566-621, constant-indexed root-constant loads from b0 space0
// can return stale rows across draws in graphics pipelines. When compiled with
// -DLARP_NVIDIA_USER_ZERO=1 (into nvidia-uz/), the host populates dword 0
// (ud[0].x) with RootType::Other(USER_ZERO) == 0, and every real row read uses
// UD(row) = ud[(row) + _larp_user_zero] so DXC emits dynamic-indexed
// cbufferLoadLegacy calls that the driver cannot fold onto the broken static path.
// Without -DLARP_NVIDIA_USER_ZERO (AMD & Intel default), UD_INIT is empty and
// UD(row) expands directly to ud[row] for bit-exact zero-overhead DXIL.
#ifdef LARP_NVIDIA_USER_ZERO
#define UD_INIT const uint _larp_user_zero = ud[0].x
#define UD(row) ud[(row) + _larp_user_zero]
#else
#define UD_INIT
#define UD(row) ud[row]
#endif

#endif
