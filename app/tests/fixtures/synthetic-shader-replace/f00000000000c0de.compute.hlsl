// A synthetic replacement shader written for the tests: no title code, never compiled or shipped.
// tools/shader-audit.mjs audits this folder into ../syntheticShaderInventory.json, which the
// Control Deck's tests read in place of a shipped inventory (no replacement shaders ship).
#include "nohitch_slots.hlsli"

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    precise float a = float(id.x) * 0.5f;
    precise float b = a + 1.0f;
    precise float c = b * b;
}
