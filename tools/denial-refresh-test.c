/* A fullscreen Wayland client that draws at a fixed frame rate and asks the
 * compositor for a matching refresh (denial_frame_timeline_v1, version 2).
 *
 * It targets one frame-timeline grant every 1/FPS seconds, draws a bar that
 * moves the same distance each frame (uneven pacing shows as judder) and a
 * row of cells that light one per frame, and prints once a second what
 * presentation feedback reports: the output's refresh and the intervals
 * between its frames.
 *
 * Usage: denial-refresh-test FPS [SECONDS] [--no-rate]
 *   --no-rate  do not ask for a refresh (what an unaware client gets)
 *
 * Build (generated protocol code next to it):
 *   for n in xdg-shell presentation-time; do
 *     x=/usr/share/wayland-protocols/stable/$n/$n.xml
 *     wayland-scanner client-header $x $n-client-protocol.h
 *     wayland-scanner private-code $x $n-protocol.c; done
 *   x=compositor/protocol/denial-frame-timeline-v1.xml
 *   wayland-scanner client-header $x denial-frame-timeline-v1-client-protocol.h
 *   wayland-scanner private-code $x denial-frame-timeline-v1-protocol.c
 *   cc -O2 -I. denial-refresh-test.c *-protocol.c -lwayland-client -lm
 */
#define _GNU_SOURCE
#include <errno.h>
#include <math.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include "xdg-shell-client-protocol.h"
#include "presentation-time-client-protocol.h"
#include "denial-frame-timeline-v1-client-protocol.h"

#define BUFFERS 3
#define CELLS 24
#define MAX_SAMPLES 1024

struct buffer {
	struct wl_buffer *wl;
	uint32_t *pixels;
	bool busy;
	/* What the buffer shows, so a frame repaints only what moved. */
	bool drawn;
	int bar_x, lit;
};

static struct wl_compositor *compositor;
static struct wl_shm *shm;
static struct xdg_wm_base *wm;
static struct wp_presentation *presentation;
static struct denial_frame_timeline_manager_v1 *timelines;
static struct wl_output *output;
static struct wl_surface *surface;
static struct denial_output_frame_timeline_v1 *timeline;
static struct denial_surface_frame_timeline_v1 *surface_timeline;
static struct buffer buffers[BUFFERS];
static int width, height, stride;
static bool configured;
static volatile sig_atomic_t running = 1;

static double fps;
static uint64_t frame_interval_ns;
static uint64_t next_due_ns;
static uint64_t frame;

/* Presentation statistics over the current second. */
static uint64_t last_presented_ns;
static double intervals[MAX_SAMPLES];
static int samples, discarded;
static uint64_t refresh_ns;
static uint64_t grant_period_ns;
static uint64_t report_at_ns;

static uint64_t now_ns(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec;
}

static void buffer_release(void *data, struct wl_buffer *wl)
{
	(void)wl;
	((struct buffer *)data)->busy = false;
}

static const struct wl_buffer_listener buffer_listener = { buffer_release };

static bool make_buffers(void)
{
	stride = width * 4;
	size_t size = (size_t)stride * (size_t)height;
	int fd = memfd_create("denial-refresh-test", MFD_CLOEXEC);
	if (fd < 0 || ftruncate(fd, (off_t)(size * BUFFERS)) < 0)
		return false;
	uint8_t *memory = mmap(NULL, size * BUFFERS, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	if (memory == MAP_FAILED)
		return false;
	struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, (int32_t)(size * BUFFERS));
	for (int i = 0; i < BUFFERS; i++) {
		buffers[i].pixels = (uint32_t *)(memory + size * (size_t)i);
		buffers[i].wl = wl_shm_pool_create_buffer(pool, (int32_t)(size * (size_t)i), width, height,
							  stride, WL_SHM_FORMAT_XRGB8888);
		wl_buffer_add_listener(buffers[i].wl, &buffer_listener, &buffers[i]);
	}
	wl_shm_pool_destroy(pool);
	close(fd);
	return true;
}

static void fill(uint32_t *pixels, int x0, int y0, int x1, int y1, uint32_t colour)
{
	if (x0 < 0)
		x0 = 0;
	if (y0 < 0)
		y0 = 0;
	if (x1 > width)
		x1 = width;
	if (y1 > height)
		y1 = height;
	for (int y = y0; y < y1; y++)
		for (int x = x0; x < x1; x++)
			pixels[y * width + x] = colour;
}

static void draw(struct buffer *b)
{
	/* Crossing the width in two seconds: the bar moves the same distance
	 * every frame, so a frame shown twice or skipped shows as a jump. */
	int bar = width / 40 > 4 ? width / 40 : 4;
	double step = (double)(width + bar) / (2.0 * fps);
	int x = (int)fmod((double)frame * step, (double)(width + bar)) - bar;
	int cell = width / CELLS;
	int lit = (int)(frame % CELLS);
	if (!b->drawn) {
		fill(b->pixels, 0, 0, width, height, 0x101418);
		for (int i = 0; i < CELLS; i++)
			fill(b->pixels, i * cell + 2, height / 8, (i + 1) * cell - 2, height / 8 + cell,
			     0x283038);
		b->drawn = true;
	} else {
		fill(b->pixels, b->bar_x, height / 4, b->bar_x + bar, height * 3 / 4, 0x101418);
		fill(b->pixels, b->lit * cell + 2, height / 8, (b->lit + 1) * cell - 2,
		     height / 8 + cell, 0x283038);
	}
	fill(b->pixels, x, height / 4, x + bar, height * 3 / 4, 0xf0f0f0);
	/* One cell lights per frame. */
	fill(b->pixels, lit * cell + 2, height / 8, (lit + 1) * cell - 2, height / 8 + cell, 0x30c060);
	b->bar_x = x;
	b->lit = lit;
}

static void report(uint64_t now)
{
	if (now < report_at_ns)
		return;
	report_at_ns = now + 1000000000ull;
	if (samples == 0) {
		printf("no frames presented\n");
		fflush(stdout);
		return;
	}
	double sorted[MAX_SAMPLES], sum = 0;
	memcpy(sorted, intervals, sizeof(double) * (size_t)samples);
	for (int i = 1; i < samples; i++)
		for (int j = i; j > 0 && sorted[j - 1] > sorted[j]; j--) {
			double t = sorted[j];
			sorted[j] = sorted[j - 1];
			sorted[j - 1] = t;
		}
	for (int i = 0; i < samples; i++)
		sum += sorted[i];
	printf("output %.2f Hz (grants %.2f Hz) | %d frames, interval mean %.2f ms, "
	       "min %.2f, p95 %.2f, max %.2f | %d discarded\n",
	       refresh_ns ? 1e9 / (double)refresh_ns : 0.0,
	       grant_period_ns ? 1e9 / (double)grant_period_ns : 0.0, samples + 1,
	       sum / samples, sorted[0], sorted[(samples * 95) / 100], sorted[samples - 1], discarded);
	fflush(stdout);
	samples = 0;
	discarded = 0;
}

static void feedback_sync_output(void *data, struct wp_presentation_feedback *f, struct wl_output *o)
{
	(void)data, (void)f, (void)o;
}

static void feedback_presented(void *data, struct wp_presentation_feedback *f, uint32_t sec_hi,
			       uint32_t sec_lo, uint32_t nsec, uint32_t refresh, uint32_t seq_hi,
			       uint32_t seq_lo, uint32_t flags)
{
	(void)data, (void)seq_hi, (void)seq_lo, (void)flags;
	uint64_t t = (((uint64_t)sec_hi << 32 | sec_lo) * 1000000000ull) + nsec;
	/* Feedback for an older frame can arrive after a newer one's. */
	if (t <= last_presented_ns) {
		wp_presentation_feedback_destroy(f);
		return;
	}
	if (last_presented_ns && samples < MAX_SAMPLES)
		intervals[samples++] = (double)(t - last_presented_ns) / 1e6;
	last_presented_ns = t;
	refresh_ns = refresh;
	wp_presentation_feedback_destroy(f);
}

static void feedback_discarded(void *data, struct wp_presentation_feedback *f)
{
	(void)data;
	discarded++;
	wp_presentation_feedback_destroy(f);
}

static const struct wp_presentation_feedback_listener feedback_listener = {
	feedback_sync_output, feedback_presented, feedback_discarded,
};

static void grant(void *data, struct denial_output_frame_timeline_v1 *t, uint32_t epoch_hi,
		  uint32_t epoch_lo, uint32_t sequence_hi, uint32_t sequence_lo, uint32_t latch_sec_hi,
		  uint32_t latch_sec_lo, uint32_t latch_nsec, uint32_t target_sec_hi,
		  uint32_t target_sec_lo, uint32_t target_nsec, uint32_t period_hi, uint32_t period_lo)
{
	(void)data, (void)latch_sec_hi, (void)latch_sec_lo, (void)latch_nsec;
	uint64_t target = (((uint64_t)target_sec_hi << 32 | target_sec_lo) * 1000000000ull) + target_nsec;
	uint64_t period = (uint64_t)period_hi << 32 | period_lo;
	grant_period_ns = period;
	if (!configured)
		return;
	/* The grant whose target is nearest each 1/FPS slot. */
	if (next_due_ns && target + period / 2 < next_due_ns)
		return;
	struct buffer *b = NULL;
	for (int i = 0; i < BUFFERS && !b; i++)
		if (!buffers[i].busy)
			b = &buffers[i];
	if (!b)
		return;
	next_due_ns = (next_due_ns && target < next_due_ns + frame_interval_ns ? next_due_ns : target) +
		      frame_interval_ns;
	draw(b);
	frame++;
	b->busy = true;
	denial_surface_frame_timeline_v1_set_target(surface_timeline, t, epoch_hi, epoch_lo,
						    sequence_hi, sequence_lo);
	wl_surface_attach(surface, b->wl, 0, 0);
	/* The bar's band and the row of cells. */
	wl_surface_damage_buffer(surface, 0, height / 4, width, height / 2);
	wl_surface_damage_buffer(surface, 0, height / 8, width, width / CELLS);
	struct wp_presentation_feedback *f = wp_presentation_feedback(presentation, surface);
	wp_presentation_feedback_add_listener(f, &feedback_listener, NULL);
	wl_surface_commit(surface);
}

static void epoch(void *data, struct denial_output_frame_timeline_v1 *t, uint32_t hi, uint32_t lo)
{
	(void)data, (void)t, (void)hi, (void)lo;
	next_due_ns = 0;
}

static void refresh_rates(void *data, struct denial_output_frame_timeline_v1 *t, struct wl_array *rates)
{
	(void)data, (void)t;
	uint32_t *rate;
	printf("output rates without a modeset:");
	wl_array_for_each(rate, rates)
		printf(" %.2f", *rate / 1000.0);
	printf(" Hz\n");
	fflush(stdout);
}

static const struct denial_output_frame_timeline_v1_listener timeline_listener = {
	grant, epoch, refresh_rates,
};

static void wm_ping(void *data, struct xdg_wm_base *b, uint32_t serial)
{
	(void)data;
	xdg_wm_base_pong(b, serial);
}

static const struct xdg_wm_base_listener wm_listener = { wm_ping };

static void xdg_configure(void *data, struct xdg_surface *x, uint32_t serial)
{
	(void)data;
	xdg_surface_ack_configure(x, serial);
	if (!configured && width > 0 && height > 0) {
		if (!make_buffers()) {
			fprintf(stderr, "no shared memory buffers\n");
			running = 0;
			return;
		}
		configured = true;
		/* The first frame maps the window; grants pace the rest. */
		draw(&buffers[0]);
		buffers[0].busy = true;
		wl_surface_attach(surface, buffers[0].wl, 0, 0);
		wl_surface_commit(surface);
	}
}

static const struct xdg_surface_listener xdg_listener = { xdg_configure };

static void toplevel_configure(void *data, struct xdg_toplevel *t, int32_t w, int32_t h,
			       struct wl_array *states)
{
	(void)data, (void)t, (void)states;
	if (!configured && w > 0 && h > 0) {
		width = w;
		height = h;
	}
}

static void toplevel_close(void *data, struct xdg_toplevel *t)
{
	(void)data, (void)t;
	running = 0;
}

static void toplevel_bounds(void *data, struct xdg_toplevel *t, int32_t w, int32_t h)
{
	(void)data, (void)t, (void)w, (void)h;
}

static void toplevel_capabilities(void *data, struct xdg_toplevel *t, struct wl_array *c)
{
	(void)data, (void)t, (void)c;
}

static const struct xdg_toplevel_listener toplevel_listener = {
	toplevel_configure, toplevel_close, toplevel_bounds, toplevel_capabilities,
};

static void global(void *data, struct wl_registry *r, uint32_t name, const char *interface,
		   uint32_t version)
{
	(void)data;
	if (!strcmp(interface, wl_compositor_interface.name))
		compositor = wl_registry_bind(r, name, &wl_compositor_interface, 4);
	else if (!strcmp(interface, wl_shm_interface.name))
		shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
	else if (!strcmp(interface, xdg_wm_base_interface.name))
		wm = wl_registry_bind(r, name, &xdg_wm_base_interface, 1);
	else if (!strcmp(interface, wp_presentation_interface.name))
		presentation = wl_registry_bind(r, name, &wp_presentation_interface, 1);
	else if (!strcmp(interface, denial_frame_timeline_manager_v1_interface.name))
		timelines = wl_registry_bind(r, name, &denial_frame_timeline_manager_v1_interface,
					     version < 2 ? version : 2);
	else if (!strcmp(interface, wl_output_interface.name) && !output)
		output = wl_registry_bind(r, name, &wl_output_interface, 1);
}

static void global_remove(void *data, struct wl_registry *r, uint32_t name)
{
	(void)data, (void)r, (void)name;
}

static const struct wl_registry_listener registry_listener = { global, global_remove };

static void stop(int signal)
{
	(void)signal;
	running = 0;
}

int main(int argc, char **argv)
{
	bool ask_rate = true;
	double seconds = 0;
	int positional = 0;
	for (int i = 1; i < argc; i++) {
		if (!strcmp(argv[i], "--no-rate"))
			ask_rate = false;
		else if (positional++ == 0)
			fps = atof(argv[i]);
		else
			seconds = atof(argv[i]);
	}
	if (fps <= 0) {
		fprintf(stderr, "usage: %s FPS [SECONDS] [--no-rate]\n", argv[0]);
		return 2;
	}
	frame_interval_ns = (uint64_t)(1e9 / fps);
	signal(SIGINT, stop);
	signal(SIGTERM, stop);

	struct wl_display *display = wl_display_connect(NULL);
	if (!display) {
		fprintf(stderr, "no Wayland display\n");
		return 1;
	}
	struct wl_registry *registry = wl_display_get_registry(display);
	wl_registry_add_listener(registry, &registry_listener, NULL);
	wl_display_roundtrip(display);
	if (!compositor || !shm || !wm || !presentation || !timelines || !output) {
		fprintf(stderr, "missing a global (the frame timeline needs Denial)\n");
		return 1;
	}
	if (wl_proxy_get_version((struct wl_proxy *)timelines) < 2 && ask_rate)
		fprintf(stderr, "the compositor's frame timeline has no refresh rates (version 1)\n");
	xdg_wm_base_add_listener(wm, &wm_listener, NULL);

	surface = wl_compositor_create_surface(compositor);
	struct xdg_surface *xdg = xdg_wm_base_get_xdg_surface(wm, surface);
	xdg_surface_add_listener(xdg, &xdg_listener, NULL);
	struct xdg_toplevel *toplevel = xdg_surface_get_toplevel(xdg);
	xdg_toplevel_add_listener(toplevel, &toplevel_listener, NULL);
	xdg_toplevel_set_title(toplevel, "Denial refresh test");
	xdg_toplevel_set_app_id(toplevel, "org.denial.RefreshTest");
	xdg_toplevel_set_fullscreen(toplevel, NULL);

	timeline = denial_frame_timeline_manager_v1_get_timeline(timelines, output);
	denial_output_frame_timeline_v1_add_listener(timeline, &timeline_listener, NULL);
	surface_timeline = denial_frame_timeline_manager_v1_get_surface_timeline(timelines, surface);
	if (ask_rate && wl_proxy_get_version((struct wl_proxy *)surface_timeline) >= 2)
		denial_surface_frame_timeline_v1_set_frame_rate(surface_timeline,
								(uint32_t)(fps * 1000.0 + 0.5));
	wl_surface_commit(surface);
	denial_output_frame_timeline_v1_set_active(timeline, 1);
	printf("drawing at %.2f fps%s\n", fps, ask_rate ? ", asking for a matching refresh" : "");
	fflush(stdout);

	uint64_t end = seconds > 0 ? now_ns() + (uint64_t)(seconds * 1e9) : 0;
	report_at_ns = now_ns() + 2000000000ull;
	struct pollfd pfd = { .fd = wl_display_get_fd(display), .events = POLLIN };
	while (running && (!end || now_ns() < end)) {
		while (wl_display_prepare_read(display) != 0)
			wl_display_dispatch_pending(display);
		wl_display_flush(display);
		if (poll(&pfd, 1, 100) > 0)
			wl_display_read_events(display);
		else
			wl_display_cancel_read(display);
		wl_display_dispatch_pending(display);
		report(now_ns());
	}
	if (surface_timeline && wl_proxy_get_version((struct wl_proxy *)surface_timeline) >= 2)
		denial_surface_frame_timeline_v1_set_frame_rate(surface_timeline, 0);
	wl_display_roundtrip(display);
	wl_display_disconnect(display);
	return 0;
}
