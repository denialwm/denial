#ifndef FEATURES_GLSL
#define FEATURES_GLSL
// The cases a compose or glass pipeline draws, as specialization constant 0.
// One program for every case takes the registers of the worst one, which
// leaves a small Adreno one or two waves for every draw. The composer makes a
// pipeline per set of cases its batches need (`record::FEATURE_*`, the same
// bits) and clears the rest: their code folds away. Without specialization
// every bit is set, and the program is the one that draws everything.
layout(constant_id = 0) const uint kFeatures = 0xffffffffu;

// Slices and client textures; windows.
#define FEATURE_SLICE 0x1u
#define FEATURE_WINDOW 0x2u
// Clipped; by more than one clip; by a path; by a rounded rectangle.
#define FEATURE_CLIP 0x4u
#define FEATURE_CLIPS 0x8u
#define FEATURE_PATH 0x10u
#define FEATURE_RRECT 0x20u
// A colour grade or app look (Draw.params.w != 0).
#define FEATURE_GRADE 0x40u
// A presentation's backing strip; a window frame around its content.
#define FEATURE_STRIP 0x80u
#define FEATURE_FRAME 0x100u
// Glass, not plain frost; its dispersion; a colour transform that is not the
// identity; a blur turned off the target's axes; frozen glass's overlay; a
// window material's own bounds (a popup inside its client-drawn shadow).
#define FEATURE_GLASS 0x200u
#define FEATURE_DISPERSION 0x400u
#define FEATURE_COLOR 0x800u
#define FEATURE_SHAPED 0x1000u
#define FEATURE_OVERLAY 0x2000u
#define FEATURE_BOUNDS 0x4000u
// A colour grade of a layered window's own layer (window.glsl).
#define FEATURE_LAYER_GRADE 0x8000u
// A layered window's layer sampled as its luma and chroma planes.
#define FEATURE_LAYER_PLANES 0x10000u
// A non-identity scrim affine (frost_scale != 1 or frost_bias != 0) on sampleFrost.
#define FEATURE_FROST_AFFINE 0x20000u
// Glass bevel wider than at least one corner radius (bevel > radius).
#define FEATURE_WIDE_BEVEL 0x40000u
// Glass wide bevel with sharp or small corners (radius < 0.25 * bevel).
#define FEATURE_SQUARE_BEVEL 0x80000u

#define HAS(feature) ((kFeatures & (feature)) != 0u)
// `cond`, where the feature can occur; false where it cannot.
#define WHEN_FEATURE(feature, cond) (HAS(feature) && (cond))
// `cond`, where the feature can occur; true where it cannot.
#define UNLESS_FEATURE(feature, cond) (!HAS(feature) || (cond))
#endif
