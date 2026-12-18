package shape;

public enum Kind {
    ROUND("r"),
    SQUARE("s") {
        @Override
        String code() {
            return upper(super.code());
        }
    };

    private final String code;

    Kind(String code) {
        this.code = code;
    }

    String code() {
        return code;
    }

    static String upper(String text) {
        return text.toUpperCase();
    }

    public static Kind of(String code) {
        for (Kind kind : values()) {
            if (kind.code().equals(code)) return kind;
        }
        return Kind.valueOf(code);
    }
}
