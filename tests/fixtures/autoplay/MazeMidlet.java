// A synthetic game for the automatic player (tests/autoplay_synth.rs): a maze
// on a full-screen canvas. Walk with 2/4/6/8 (or the arrows); the door (D)
// opens only with the key (K); reaching the exit (E) wins. The state is in
// statics: the player's cell, the key, the steps, the end.

import javax.microedition.lcdui.Canvas;
import javax.microedition.lcdui.Display;
import javax.microedition.lcdui.Graphics;
import javax.microedition.midlet.MIDlet;

public class MazeMidlet extends MIDlet {
    static final String[] MAP = {
        "############",
        "#S...#.....#",
        "#.##.#.###.#",
        "#.#..#...#.#",
        "#.#.####.#.#",
        "#.#....#.#.#",
        "#.####.#.#.#",
        "#....#...#.#",
        "####.#####D#",
        "#K...#....E#",
        "############",
    };
    static int px = 1, py = 1;
    static int hasKey = 0;
    static int won = 0;
    static int steps = 0;
    boolean started;

    protected void startApp() {
        if (started) {
            return;
        }
        started = true;
        Board b = new Board();
        b.setFullScreenMode(true);
        Display.getDisplay(this).setCurrent(b);
    }

    protected void pauseApp() {}

    protected void destroyApp(boolean unconditional) {}

    static char at(int x, int y) {
        return MAP[y].charAt(x);
    }

    static void move(int dx, int dy) {
        if (won == 1) {
            return;
        }
        int nx = px + dx, ny = py + dy;
        char c = at(nx, ny);
        if (c == '#' || (c == 'D' && hasKey == 0)) {
            return;
        }
        px = nx;
        py = ny;
        steps++;
        if (c == 'K') {
            hasKey = 1;
        }
        if (c == 'E') {
            won = 1;
        }
    }

    static class Board extends Canvas {
        protected void keyPressed(int k) {
            int a = getGameAction(k);
            if (k == KEY_NUM2 || a == UP) {
                move(0, -1);
            } else if (k == KEY_NUM8 || a == DOWN) {
                move(0, 1);
            } else if (k == KEY_NUM4 || a == LEFT) {
                move(-1, 0);
            } else if (k == KEY_NUM6 || a == RIGHT) {
                move(1, 0);
            }
            repaint();
        }

        protected void paint(Graphics g) {
            g.setColor(0x000000);
            g.fillRect(0, 0, getWidth(), getHeight());
            for (int y = 0; y < MAP.length; y++) {
                for (int x = 0; x < MAP[y].length(); x++) {
                    char c = at(x, y);
                    int col = c == '#' ? 0x406040 : c == 'D' ? (hasKey == 1 ? 0x303030 : 0xa06020)
                        : c == 'K' ? (hasKey == 1 ? 0x303030 : 0xffd000) : c == 'E' ? 0x2040ff : 0x303030;
                    g.setColor(col);
                    g.fillRect(x * 20, 20 + y * 20, 19, 19);
                }
            }
            g.setColor(won == 1 ? 0x00ff00 : 0xff2020);
            g.fillRect(px * 20 + 4, 20 + py * 20 + 4, 11, 11);
        }
    }
}
